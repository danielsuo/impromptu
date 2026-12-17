import type { TableColumn } from '@imp/components';

export type QuotaRegime =
  | 'shared_guardrail'
  | 'windowed_pool'
  | 'rate_ceiling'
  | 'unmetered'
  | 'unknown';

export type UsageExplorerMode = 'explore' | 'slots' | 'pools' | 'guardrails';

export type UsageTimeWindow = '15m' | '1h' | '6h' | '20h' | '24h' | 'all';

export type UsageMetricId =
  | 'requests'
  | 'rpm'
  | 'qps'
  | 'tokens_all'
  | 'tokens_uncached'
  | 'tokens_cached'
  | 'tokens_out'
  | 'tokens_thought'
  | 'tok_per_s'
  | 'cache_hit_pct'
  | 'quota_remaining_pct'
  | 'error_429_pct'
  | 'latency_p95_ms';

export type UsageGroupBy =
  | 'model'
  | 'agent'
  | 'source'
  | 'pool'
  | 'endpoint'
  | 'token_type'
  | 'total'
  | 'mine_vs_all';

export type GuardrailDimId = 'qps' | 'input_tps' | 'output_tps';

export interface GuardrailRateBounds {
  maxQps: number;
  maxQpsShare: number;
  maxInputTps: number;
  maxInputTpsShare: number;
  maxOutputTps: number;
  maxOutputTpsShare: number;
  minUserRequestsInWindow: number;
  windowSeconds: number;
  clampHours: number | null;
  overloadErrorRateThreshold: number | null;
  requireEndpointOverload?: boolean;
}

export interface GuardrailPoint {
  tsMs: number;
  mineRequests: number;
  mineQps: number;
  mineInputTps: number;
  mineUncachedInputTps?: number | null;
  mineOutputTps: number;
  endpointQps: number;
  endpointInputTps: number;
  endpointUncachedInputTps?: number | null;
  endpointOutputTps: number;
  qpsShare: number;
  inputTpsShare: number;
  outputTpsShare: number;
  endpointOverloaded: boolean;
  volumeFloorMet: boolean;
  wouldTrigger: boolean;
  overloadErrorPct: number;
}

export interface GuardrailFrequency24h {
  overloadedBuckets: number;
  aboveFloorBuckets: number;
  aboveShareBuckets: number;
  overBothDimBuckets: number;
  trippedBuckets: number;
  totalBuckets: number;
}

export interface SourceLinkItem {
  kind: string;
  label: string;
  target: string;
  url?: string;
  path?: string;
  detail?: string;
  surface?: string;
  primary?: boolean;
}

export interface GuardrailBoundsInfo {
  status: string;
  statusDetail: string;
  userSource: string;
  userSourceLabel: string;
  endpointSource: string;
  endpointSourceLabel: string;
  agentScopeNote?: string;
  endpointKey: string;
  endpointDisplay?: string;
  slotId: string;
  updatedMs: number | null;
  bounds: GuardrailRateBounds | null;
  frequency24h: GuardrailFrequency24h | null;
  latest?: GuardrailPoint | null;
  series24h: GuardrailPoint[];
  sourceLinks: SourceLinkItem[];
}

export interface GuardrailPointMetrics {
  tsMs: number;
  mine: number;
  total: number;
  minFloor: number;
  shareCap: number;
  effectiveCeiling: number;
  theta: number;
  share: number;
  overloaded: boolean;
  aboveFloor: boolean;
  aboveShare: boolean;
  overBoth: boolean;
  tripped: boolean;
  proximity: number;
  gap: number;
}

export interface GuardrailDimSummary {
  id: GuardrailDimId;
  label: string;
  unit: string;
  theta: number;
  minFloor: number;
  nowVal: number;
  nowTotal: number;
  nowShare: number;
  nowShareCap: number;
  nowProximity: number;
  peakProximity: number;
  peakGap: number;
  peakMine: number;
  peakCap: number;
  peakTsMs: number;
  aboveFloorCount: number;
  aboveShareCount: number;
  overBothCount: number;
  trippedCount: number;
  totalBuckets: number;
  points: GuardrailPointMetrics[];
}

export type GuardrailVerdict = 'CLEAR' | 'WATCH' | 'SLOT OVERLOADED' | 'TRIPPED';

export interface GuardrailSummary {
  verdict: GuardrailVerdict;
  verdictTone: 'ok' | 'warn' | 'bad';
  liveProximity: number;
  liveDim: GuardrailDimId;
  peakProximity: number;
  peakDim: GuardrailDimId;
  peakGap: number;
  peakTsMs: number;
  frequency: GuardrailFrequency24h;
  dims: Record<GuardrailDimId, GuardrailDimSummary>;
  sanitizedDetail: string;
}

export interface WindowRateDimension {
  id: GuardrailDimId;
  unit: string;
  theta: number;
  minFloor: number;
  mine: number;
  total: number;
  shareCap: number;
  effCap: number;
  proximity: number;
  floorDriven: boolean;
}

export interface WindowRateSummary {
  winId: SlotPoolIntervalId;
  winShort: string;
  winLabel: string;
  dims: Record<GuardrailDimId, WindowRateDimension>;
  dominantDim: GuardrailDimId;
  proximity: number;
}

export interface UsageWindowCounts {
  reqs: number;
  rpm: number;
  tokensIn: number;
  uncachedInputTokens: number;
  tokensCached: number;
  tokensOut: number;
  tokensThought: number;
  totalTokens: number;
  errors429: number;
  cacheHitPct: number | null;
}

export interface SlotVariantRow {
  model: string;
  reqs: number;
  tokensIn: number;
  uncachedInputTokens: number;
  tokensCached: number;
  tokensOut: number;
  tokensThought: number;
  totalTokens: number;
  errors429: number;
}

/** Multi-window selection key for slot telemetry comparison cards. */
export type SlotTelemetryWindowId = '1h' | '6h' | '24h' | '7d' | 'peak_hour';

/** Unified Tier 2 comparison interval (includes 5m live guardrail rates + multi-hour telemetry). */
export type SlotPoolIntervalId = '5m' | SlotTelemetryWindowId;

/** Series overlay layer selector for multi-slot 7d comparison plots. */
export type SlotTelemetryCompareLayer = 'pool' | 'fair_share' | 'user';

/** Aggregated per-user telemetry totals for a single comparison window. */
export interface SlotTelemetryUserTotals {
  requests: number;
  errors429: number;
  tokensIn: number;
  tokensCached: number;
  tokensOut: number;
  tokensThought: number;
  totalTokens: number;
  cacheHitPct: number | null;
  deniedPct: number | null;
}

/** Fair-share threshold totals (e.g., 25% of pool) for a single comparison window. */
export interface SlotTelemetryShareTotals {
  requests: number;
  denied429: number;
  tokensIn: number;
  tokensOut: number;
  tokensThought: number;
  totalTokens: number;
}

/** Pool-wide serving, compute, and latency totals for a single comparison window. */
export interface SlotTelemetryPoolTotals {
  requests: number;
  denied429: number;
  tokensIn: number;
  tokensOut: number;
  tokensThought: number;
  totalTokens: number;
  cacheHitPct: number | null;
  deniedPct: number | null;
  smearedComputeUnits: number;
  admittedComputeUnits: number;
  backendGeneratedTokens: number;
  gatewayGeneratedTokens: number;
  ttftP50Ms: number | null;
  ttftMeanMs: number | null;
  decodeSlotUtilPct: number | null;
}

/** Provider-supplied chart and KPI display labels injected from the backend adapter. */
export interface SlotTelemetryLabels {
  computeTitle: string;
  computeKpiTitle: string;
  computeSub: string;
  genParityTitle: string;
  genParityKpiTitle: string;
  genParityPrimary: string;
  genParitySecondary: string;
}

/** Single multi-window telemetry slice including observed local & pool coverage hours. */
export interface SlotTelemetryWindow {
  tsMs: number | null;
  userObservedHours?: number;
  poolObservedHours?: number;
  poolInObservedHours?: number;
  poolOutObservedHours?: number;
  poolThinkObservedHours?: number;
  poolDeniedObservedHours?: number;
  poolSmearedObservedHours?: number;
  poolAdmittedObservedHours?: number;
  poolComputeObservedHours?: number;
  poolBackendGenObservedHours?: number;
  poolGatewayGenObservedHours?: number;
  totalHours?: number;
  user: SlotTelemetryUserTotals;
  fairShare: SlotTelemetryShareTotals;
  pool: SlotTelemetryPoolTotals;
}

/** Single 1-hour bucket in the 7-day slot telemetry series with nullable gap fields. */
export interface SlotTelemetryPoint {
  tsMs: number;
  userRequests: number | null;
  userErrors429: number | null;
  userTokensIn: number | null;
  userTokensCached: number | null;
  userTokensOut: number | null;
  userTokensThought: number | null;
  userTotalTokens: number | null;
  userCacheHitPct: number | null;
  poolRequests: number | null;
  poolDenied429: number | null;
  poolTokensIn: number | null;
  poolTokensOut: number | null;
  poolTokensThought: number | null;
  poolTotalTokens: number | null;
  poolOrigPrefillTokens: number | null;
  poolCacheHitTokens: number | null;
  poolCacheHitPct: number | null;
  poolSmearedComputeUnits: number | null;
  poolAdmittedComputeUnits: number | null;
  poolBackendGeneratedTokens: number | null;
  poolTtftP50Ms: number | null;
  poolTtftMeanMs: number | null;
  poolDecodeSlotUtilPct: number | null;
}

/** Complete 7-day slot telemetry and multi-window quota comparison payload for one slot. */
export interface SlotTelemetryInfo {
  slotId: string;
  label: string;
  servingPath: string;
  backingRecipe: string;
  quotaPolicy: string;
  fairShareFraction: number;
  status: string;
  statusDetail: string;
  denyReasons: string[];
  labels: SlotTelemetryLabels;
  updatedMs: number | null;
  windows: {
    w1h: SlotTelemetryWindow;
    w6h: SlotTelemetryWindow;
    w24h: SlotTelemetryWindow;
    w7d: SlotTelemetryWindow;
    peakHour: SlotTelemetryWindow;
  };
  series7d: SlotTelemetryPoint[];
}

export interface SlotEndpointTotals {
  reqs1h: number | null;
  rpm: number | null;
  reqs24h: number | null;
  tokens24h: number | null;
  nonCachedTokens24h: number | null;
  capacity429Pct: number | null;
  userQuota429Pct: number | null;
  errors5xxPct: number | null;
}

export interface SlotEndpointRow {
  endpoint: string;
  mine1h: UsageWindowCounts;
  mine24h: UsageWindowCounts;
  allUsers: SlotEndpointTotals | null;
}

export interface SlotRollupItem {
  slotId: string;
  label: string;
  provider: string;
  surface: string;
  endpoint: string;
  servingPathDisplay?: string;
  endpointDisplay?: string;
  bucketKey: string;
  variants: string[];
  activeAgents: string[];
  activeAgentsNow?: string[];
  recentAgents24h?: string[];
  bySource?: Record<string, UsageSummaryEntityRow>;
  byEndpoint?: SlotEndpointRow[];
  mine5m?: UsageWindowCounts | null;
  mine1h: UsageWindowCounts;
  mine24h: UsageWindowCounts;
  allUsers1hRpm: number | null;
  allUsers1hReqs: number | null;
  capacity429Pct: number | null;
  userQuota429Pct: number | null;
  errors5xxPct: number | null;
  variantBreakdown: SlotVariantRow[];
  guardrailBounds: GuardrailBoundsInfo | null;
  slotTelemetry?: SlotTelemetryInfo | null;
  sourceLinks: SourceLinkItem[];
}

export interface EndpointRollupItem {
  endpoint: string;
  provider: string;
  surface: string;
  models: string[];
  activeAgents: string[];
  mine1h: UsageWindowCounts;
  mine24h: UsageWindowCounts;
  allUsers1hRpm: number | null;
  allUsers1hReqs: number | null;
  capacity429Pct: number | null;
  errors5xxPct: number | null;
  sourceLinks: SourceLinkItem[];
}

export interface QuotaBucketItem {
  bucketKey: string;
  label: string;
  provider: string;
  window: string;
  noLimit: boolean;
  remainingFraction: number | null;
  remainingPct: number | null;
  usedPct: number | null;
  burnPctPerHr: number | null;
  etaToExhaustMs: number | null;
  resetTimeMs: number | null;
  capacity: number | null;
  capacityUnit: string;
  weightsText: string;
  topModels: string[];
  activeAgents: string[];
  activeAgentsNow?: string[];
  recentAgents24h?: string[];
  activeAgentsCount: number;
  scope: string;
  aggregateRpm: number | null;
  aggregateCapacity429Pct: number | null;
  aggregateUserQuota429Pct: number | null;
  aggregateErrors5xxPct: number | null;
  sourceLinks: SourceLinkItem[];
  guardrailBounds: GuardrailBoundsInfo | null;
}

export interface CatalogModelItem {
  id: string;
  label: string;
  provider: string;
  bucketKey: string;
  slotId: string;
  endpoint: string;
  surface: string;
  noLimit: boolean;
  quotaPct: number | null;
  activeAgents: string[];
  aggregateRpm: number | null;
  aggregateCapacity429Pct: number | null;
  aggregateErrors5xxPct: number | null;
  mineReqs1h: number;
  mineTokens24h: number;
  status: string;
}

export interface TraceBucketPoint {
  tsMs: number;
  requests: number;
  requestsPerMin: number;
  tokensIn: number;
  uncachedInputTokens: number;
  tokensCached: number;
  tokensOut: number;
  tokensThought: number;
  totalTokens: number;
  tokensPerMin: number;
  cacheHitRatio: number | null;
  errors429: number;
  latencyP50Ms: number | null;
  latencyP95Ms: number | null;
  latencyP99Ms: number | null;
}

export interface SlotLatencySummary {
  slotId: string;
  requests: number;
  errors429: number;
  latencyP50Ms: number | null;
  latencyP95Ms: number | null;
  latencyP99Ms: number | null;
}

export interface GroupedSeriesItem {
  key: string;
  label: string;
  requests: number;
  totalTokens: number;
  sharePct?: number;
  isOthers?: boolean;
  points: TraceBucketPoint[];
}

export interface AgentSeriesItem {
  agent: string;
  totalTokens: number;
  requests: number;
  sharePct: number;
  lastModel: string;
  isOthers: boolean;
  points: TraceBucketPoint[];
}

export interface QuotaSampleItem {
  tsMs: number;
  bucketKey: string;
  remainingPct: number | null;
  requests: number;
  tokensIn: number;
  tokensCached: number;
  tokensOut: number;
  tokensThought: number;
  errors429: number;
}

export interface UsageSummaryEntityRow {
  key: string;
  requests: number;
  rpm: number;
  tokensIn: number;
  uncachedInputTokens: number;
  tokensCached: number;
  tokensOut: number;
  tokensThought: number;
  totalTokens: number;
  errors429: number;
  latencyP50Ms: number | null;
  latencyP95Ms: number | null;
  latencyP99Ms: number | null;
  sharePct: number;
}

export interface UsageModelBreakdownRow {
  model: string;
  requests: number;
  rpm: number;
  tokensIn: number;
  uncachedInputTokens: number;
  tokensCached: number;
  tokensOut: number;
  tokensThought: number;
  totalTokens: number;
  errors429: number;
  latencyP50Ms: number | null;
  latencyP95Ms: number | null;
  latencyP99Ms: number | null;
  sharePct: number;
}

export interface QuotaHistoryPayload {
  window: UsageTimeWindow;
  sinceMs: number;
  untilMs: number;
  nowMs: number;
  stepMs: number;
  effectiveWindowMins: number;
  groupedBy: string;
  queryFilter: string;
  traceBuckets: TraceBucketPoint[];
  byAgentSeries: AgentSeriesItem[];
  groupedSeries: GroupedSeriesItem[];
  perSlotLatency: Record<string, SlotLatencySummary>;
  perModel: UsageModelBreakdownRow[];
  perAgent: Record<string, UsageSummaryEntityRow>;
  perSource: Record<string, UsageSummaryEntityRow>;
  perSource24h: Record<string, UsageSummaryEntityRow>;
  perBucket: Record<string, UsageSummaryEntityRow>;
  perEndpoint: Record<string, UsageSummaryEntityRow>;
  samples: QuotaSampleItem[];
  quotaBuckets: QuotaBucketItem[];
  slotRollups: SlotRollupItem[];
  endpointRollups: EndpointRollupItem[];
  models: CatalogModelItem[];
  activeAgents: Array<{ agentId: string; model: string; status: string }>;
}

export interface UsageExplorerState {
  mode: UsageExplorerMode;
  tw: UsageTimeWindow;
  metric: UsageMetricId;
  groupBy: UsageGroupBy;
  query: string;
  focus: string;
  scale: 'linear' | 'log';
  guardrailHighlight: 'all' | 'overloaded' | 'above_floor' | 'above_share' | 'tripped';
  hiddenSeries: Set<string>;
  pendingModelRoute?: string;
  slotPoolTelemetryWin?: SlotPoolIntervalId;
  slotPoolTelemetryLayer?: SlotTelemetryCompareLayer;
}

export interface BreakdownTableRow extends Record<string, unknown> {
  key: string;
  entity: string;
  sublabel: string;
  regime: string;
  requests: number;
  rpm: number;
  totalTokens: number;
  uncachedIn: number;
  cachedIn: number;
  outputTokens: number;
  thoughtTokens: number;
  cacheHitPct: number | null;
  errors429: number;
  latencyP50Ms: number | null;
  latencyP95Ms: number | null;
  latencyP99Ms: number | null;
  quotaRemainingPct?: number | null;
  sharePct: number;
}

export type BreakdownColumns = TableColumn<BreakdownTableRow>[];

export interface UsageQuotaHostAdapter {
  state: () => Record<string, unknown>;
  api: <T = Record<string, unknown>>(
    path: string,
    opts?: { signal?: AbortSignal; method?: string; body?: unknown },
  ) => Promise<{ ok: boolean; status?: number; data?: T; error?: string }>;
  el: <K extends keyof HTMLElementTagNameMap>(
    tag: K,
    attrs?: Record<string, string>,
    ...children: Array<Node | string | null | undefined>
  ) => HTMLElementTagNameMap[K];
  toast: (text: string, level?: 'info' | 'ok' | 'warn' | 'err', ms?: number) => void;
  fmtCompact: (v: unknown) => string;
  fmtNumber: (v: unknown, opts?: Intl.NumberFormatOptions) => string;
  fmtPct: (v: unknown, digits?: number) => string;
  fmtRelTime: (ms: number | null | undefined) => string;
  openModelsWindow?: (query?: string) => Promise<void> | void;
  openAgentSwitch?: (slotOrModel?: string) => Promise<void> | void;
  activateUsageWindow?: () => Promise<void> | void;
  getCurrentWindowName?: () => string;
}
