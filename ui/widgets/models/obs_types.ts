/** Shared Observatory type `ObsFilterKind`. */
export type ObsFilterKind = 'all' | 'starred' | 'live' | 'issues' | 'unthrottled' | 'in_config';
/** Shared Observatory type `ObsViewKind`. */
export type ObsViewKind = 'models' | 'slots' | 'surfaces';
/** Shared Observatory type `ObsQuotaRegime`. */
export type ObsQuotaRegime = 'shared_guardrail' | 'windowed_pool' | 'rate_ceiling' | 'unmetered' | 'unknown';

/** Shared Observatory type `ObsUsageQuotaDeepLinkOpts`. */
export interface ObsUsageQuotaDeepLinkOpts {
  mode?: 'explore' | 'slots' | 'pools' | 'guardrails';
  slot?: string;
  pool?: string;
  model?: string;
  agent?: string;
  q?: string;
}
/** Shared Observatory type `ObsGroupDim`. */
export type ObsGroupDim =
  | 'bucket'
  | 'provider'
  | 'status'
  | 'surface'
  | 'scope'
  | 'slot'
  | 'regime'
  | 'flat';
/** Shared Observatory type `ObsSortKey`. */
export type ObsSortKey = 'size' | 'quota' | 'reset' | 'burn' | 'usage' | 'agents' | 'status' | 'name';
/** Shared Observatory type `ObsSortDir`. */
export type ObsSortDir = 'asc' | 'desc';

/** Shared Observatory type `ObsSortSpec`. */
export interface ObsSortSpec {
  key: ObsSortKey;
  dir: ObsSortDir;
}

/** Shared Observatory type `ObsProbeItem`. */
export interface ObsProbeItem {
  target: string;
  status: string;
  httpStatus: number | null;
  latencyMs: number | null;
  detail: string;
  probedAtMs: number | null;
}

/** Shared Observatory type `ObsEndpointInfo`. */
export interface ObsEndpointInfo {
  surface: string;
  url: string;
  transport: string;
  project: string;
  targetId: string;
  backingModel: string;
  servingPath: string;
  configPath: string;
  configLine: number | null;
  configUrl: string;
  status: string;
  detail: string;
}

/** Shared Observatory type `ObsAggregateSample`. */
export interface ObsAggregateSample {
  surface: string;
  reqs1h: number;
  rpm: number;
  throttled1h: number;
  errors1h: number;
  throttlePct: number;
  errorPct: number;
  poolLevel?: boolean;
  capacity429_1h?: number | null;
  capacity429Pct?: number | null;
  userQuota429_1h?: number | null;
  userQuota429Pct?: number | null;
  errors5xx1h?: number | null;
  errors5xxPct?: number | null;
  reqs24h?: number | null;
  tokens24h?: number | null;
  nonCachedTokens24h?: number | null;
}

/** Shared Observatory type `ObsUsageWindowCounts`. */
export interface ObsUsageWindowCounts {
  requests: number;
  errors429: number;
  errors429Tracked?: boolean;
  estWeightedUnits?: number | null;
  weightedUnitLabel?: string | null;
  rpm?: number | null;
  throttlePct?: number;
  tokensIn: number;
  tokensCached: number;
  tokensOut: number;
  tokensThought: number;
  nonCachedTokens: number;
  totalTokens: number;
}

/** Shared Observatory type `ObsMineVsAllInput`. */
export interface ObsMineVsAllInput {
  mine1h: ObsUsageWindowCounts;
  mine24h: ObsUsageWindowCounts;
  mineAll: ObsUsageWindowCounts;
  allUsers1h: ObsAllUsersWindow | null;
  scopeNote?: string;
  compact?: boolean;
}

/** Shared Observatory type `ObsMyUsageEndpointWindow`. */
export interface ObsMyUsageEndpointWindow {
  w1h: ObsUsageWindowCounts;
  w24h: ObsUsageWindowCounts;
  wall: ObsUsageWindowCounts;
  lastUsedMs: number | null;
  activeAgents: string[];
}

/** Shared Observatory type `ObsMyUsage`. */
export interface ObsMyUsage {
  scope: string;
  source: string;
  endpoint: string;
  w1h: ObsUsageWindowCounts;
  w24h: ObsUsageWindowCounts;
  wall: ObsUsageWindowCounts;
  lastUsedMs: number | null;
  activeAgents: string[];
  endpoints: Record<string, ObsMyUsageEndpointWindow>;
}

/** Shared Observatory type `ObsAllUsersWindow`. */
export interface ObsAllUsersWindow {
  reqs1h: number;
  rpm: number;
  throttled1h: number;
  errors1h: number;
  throttlePct: number;
  errorPct: number;
  poolLevel?: boolean;
  capacity429_1h?: number | null;
  capacity429Pct?: number | null;
  userQuota429_1h?: number | null;
  userQuota429Pct?: number | null;
  errors5xx1h?: number | null;
  errors5xxPct?: number | null;
  reqs24h?: number | null;
  tokens24h?: number | null;
  nonCachedTokens24h?: number | null;
}

/** Shared Observatory type `ObsSlotEndpointRow`. */
export interface ObsSlotEndpointRow {
  endpoint: string;
  mine1h: ObsUsageWindowCounts;
  mine24h: ObsUsageWindowCounts;
  mineAll: ObsUsageWindowCounts;
  allUsers1h: ObsAllUsersWindow | null;
}

/** Shared Observatory type `ObsSlotVariantRow`. */
export interface ObsSlotVariantRow {
  model: string;
  mine1h: ObsUsageWindowCounts;
  mine24h: ObsUsageWindowCounts;
  allUsers1h: ObsAllUsersWindow | null;
}

/** Shared Observatory type `ObsGuardrailRateBounds`. */
export interface ObsGuardrailRateBounds {
  windowSeconds: number;
  minEndpointQps: number;
  overloadErrorRateThreshold: number;
  requireEndpointOverload: boolean;
  minUserRequestsInWindow: number;
  maxQps: number;
  maxQpsShare: number;
  maxInputTps: number;
  maxInputTpsShare: number;
  maxOutputTps: number;
  maxOutputTpsShare: number;
  clampHours: number;
}

/** Shared Observatory type `ObsGuardrailPoint`. */
export interface ObsGuardrailPoint {
  tsMs: number;
  endpointQps: number;
  overloadErrorRate: number;
  endpointOverloaded: boolean;
  endpointInputTps: number;
  endpointUncachedInputTps: number | null;
  endpointOutputTps: number;
  mineRequests: number;
  mineQps: number;
  mineInputTps: number;
  mineUncachedInputTps: number | null;
  mineOutputTps: number;
  qpsShare: number;
  inputTpsShare: number;
  uncachedInputTpsShare: number | null;
  outputTpsShare: number;
  volumeFloorMet: boolean;
  wouldTrigger: boolean;
}

/** Shared Observatory type `ObsGuardrailPeak24h`. */
export interface ObsGuardrailPeak24h {
  maxEndpointQps: number;
  maxOverloadErrorRate: number;
  overloadedBuckets: number;
  maxMineRequests: number;
  maxMineQps: number;
  maxMineInputTps: number;
  maxMineOutputTps: number;
  maxQpsShare: number;
  maxInputTpsShare: number;
  maxOutputTpsShare: number;
  triggeredBuckets: number;
  bucketCount: number;
}

/** Precomputed 24h guardrail summary totals attached when `series24h` is trimmed. */
export interface ObsGuardrailTotals24h {
  reqs24h: number;
  tokens24h: number;
  nonCachedTokens24h: number | null;
}

/** Shared Observatory type `ObsGuardrailBounds`. */
export interface ObsGuardrailBounds {
  status: string;
  statusDetail: string;
  endpoint: string;
  windowSeconds: number;
  updatedMs: number;
  userSource: string;
  userSourceLabel: string;
  endpointSource: string;
  endpointSourceLabel: string;
  bounds: ObsGuardrailRateBounds | null;
  latest: ObsGuardrailPoint | null;
  peak24h: ObsGuardrailPeak24h | null;
  totals24h?: ObsGuardrailTotals24h | null;
  series24h: ObsGuardrailPoint[];
  sourceLinks: ImpSourceLink[];
}

/** Shared Observatory type `ObsCmdSlotRollup`. */
export interface ObsCmdSlotRollup {
  slotId: string;
  label: string;
  tier: string;
  servingPath: string;
  variants: string[];
  mine1h: ObsUsageWindowCounts;
  mine24h: ObsUsageWindowCounts;
  mineAll: ObsUsageWindowCounts;
  lastUsedMs: number | null;
  activeAgents: string[];
  allUsers1h: ObsAllUsersWindow | null;
  byEndpoint: ObsSlotEndpointRow[];
  variantBreakdown: ObsSlotVariantRow[];
  sourceLinks: ImpSourceLink[];
  guardrailBounds?: ObsGuardrailBounds | null;
}

/** Shared Observatory type `ObsEndpointRollup`. */
export interface ObsEndpointRollup {
  endpoint: string;
  endpointInferred?: boolean;
  endpointLabel?: string;
  provider: string;
  servingPaths: string[];
  telemetryStatus: string;
  mine1h: ObsUsageWindowCounts;
  mine24h: ObsUsageWindowCounts;
  mineAll: ObsUsageWindowCounts;
  activeAgents: string[];
  lastUsedMs: number | null;
  allUsers1h: ObsAllUsersWindow | null;
  surfaceTotals?: ObsAllUsersWindow | null;
  modelCount: number;
  sourceLinks: ImpSourceLink[];
}

/** Shared Observatory type `ObsMineUsageSummary`. */
export interface ObsMineUsageSummary {
  source: string;
  w1h: ObsUsageWindowCounts;
  w24h: ObsUsageWindowCounts;
  wall: ObsUsageWindowCounts;
  activeAgents: string[];
  sourceLinks: ImpSourceLink[];
}

/** Shared Observatory type `ObsModelUsageRow`. */
export interface ObsModelUsageRow {
  model: string;
  requests: number;
  uncachedInputTokens: number;
  cachedTokens: number;
  thoughtTokens: number;
  outputTokens: number;
  nonCachedTokens: number;
  totalTokens: number;
  errors429: number;
}

/** Shared Observatory type `ObsModel`. */
export interface ObsModel {
  id: string;
  slug: string;
  displayName: string;
  provider: string;
  surface: string;
  surfaces: string[];
  bucketKey: string;
  bucketId: string;
  buckets: string[];
  status: string;
  available: boolean;
  blocked: boolean;
  inConfig: boolean;
  noLimit: boolean;
  sheddable: boolean;
  quotaPct: number | null;
  cooldownUntil: number | null;
  lastError: string;
  probeDetail: string;
  latencyMs: number | null;
  maxTokens: number | null;
  maxOutputTokens: number | null;
  costShorthand: string;
  costSummary: string;
  weightsText: string;
  aliases: string[];
  rewrites: string[];
  droppedFrom: string[];
  probes: ObsProbeItem[];
  endpoints: ObsEndpointInfo[];
  aggregateReqs1h: number | null;
  aggregateRpm: number | null;
  aggregateThrottled1h: number | null;
  aggregateThrottlePct: number | null;
  aggregateErrorPct: number | null;
  aggregatePoolLevel?: boolean;
  aggregateCapacity429_1h?: number | null;
  aggregateCapacity429Pct?: number | null;
  aggregateUserQuota429_1h?: number | null;
  aggregateUserQuota429Pct?: number | null;
  aggregateErrors5xx1h?: number | null;
  aggregateErrors5xxPct?: number | null;
  aggregateReqs24h?: number | null;
  aggregateTokens24h?: number | null;
  aggregateNonCachedTokens24h?: number | null;
  aggregateScope: string;
  aggregateSamples: ObsAggregateSample[];
  configSource?: string;
  rpmLimit?: number | null;
  tpmLimit?: number | null;
  tier?: string;
  flagsSummary?: string;
  runtimeMode?: string;
  interactive?: boolean | null;
  slotFamily: string;
  slotLabel: string;
  slotTier: string;
  servingPath: string;
  myUsage: ObsMyUsage | null;
  sourceLinks: ImpSourceLink[];
  guardrailBounds?: ObsGuardrailBounds | null;
}

/** Shared Observatory type `ObsQuotaBucket`. */
export interface ObsQuotaBucket {
  bucketKey: string;
  bucketId: string;
  displayName: string;
  provider: string;
  surface: string;
  sharingScope: string;
  capacity: number | null;
  capacityUnit: string;
  window: string;
  noLimit: boolean;
  sheddable: boolean;
  remainingFraction: number | null;
  remainingPct: number | null;
  usedPct: number | null;
  remainingUnitsEst: number | null;
  usedUnitsEst: number | null;
  resetTimeMs: number | null;
  resetInMs: number | null;
  burnPctPerHr: number | null;
  deltaPct: number | null;
  activeAgentsCount: number;
  assignedAgentsCount: number;
  rules: string[];
  isFallback: boolean;
  aggregateReqs1h: number | null;
  aggregateRpm: number | null;
  aggregateThrottlePct: number | null;
  aggregateCapacity429Pct?: number | null;
  aggregateErrors5xxPct?: number | null;
  aggregateReqs24h?: number | null;
  aggregateTokens24h?: number | null;
  aggregateNonCachedTokens24h?: number | null;
  sharedModelCount?: number | null;
  topModels?: string[];
  burnWindowLabel?: string;
  surfaceAggregateTotals?: Record<string, ObsAllUsersWindow> | null;
  rpmLimit?: number | null;
  tpmLimit?: number | null;
  mechanics?: string;
  sourceLinks: ImpSourceLink[];
}

/** Shared Observatory type `ObsFlatRowEntry`. */
export interface ObsFlatRowEntry {
  model: ObsModel;
  bucket: ObsQuotaBucket | undefined;
  lanes?: Array<{ model: ObsModel; bucket: ObsQuotaBucket | undefined }>;
}

/** Shared Observatory type `ObsModelGroup`. */
export interface ObsModelGroup {
  key: string;
  title: string;
  subtitle: string;
  bucket: ObsQuotaBucket | null;
  models: ObsModel[];
  entries?: ObsFlatRowEntry[];
  isFallback: boolean;
}

/** Shared Observatory type `ObsSwitchRec`. */
export interface ObsSwitchRec {
  storeId: string;
  agentId: string;
  currentModel: string;
  currentBucket: string;
  currentHeadroomPct: number | null;
  reason: string;
  severity: string;
  recommendedModel: string;
  recommendedBucket: string;
  recommendedHeadroomPct: number | null;
}

/** Shared Observatory type `ObsUsageSummary`. */
export interface ObsUsageSummary {
  requests: number;
  tokensIn: number;
  tokensCached: number;
  tokensOut: number;
  tokensThought: number;
  nonCachedTokens: number;
  errors429: number;
}

/** Shared Observatory type `ObsAgentRef`. */
export interface ObsAgentRef {
  id: string;
  storeId: string;
  model: string;
  online: boolean;
  liveStatus: string;
  workingOn: string;
}

/** Shared Observatory type `ObsQuotaSample`. */
export interface ObsQuotaSample {
  bucketKey: string;
  tsMs: number;
  remainingPct: number | null;
}

/** Shared Observatory type `ObsStoreState`. */
export interface ObsStoreState
  extends Omit<StoreState, 'quota_buckets' | 'switch_plan' | 'usage_summary'> {
  quota_buckets?: Array<Record<string, unknown>>;
  switch_plan?: Array<Record<string, unknown>>;
  usage_summary?: Record<string, unknown>;
  slot_rollups?: Array<Record<string, unknown>>;
  endpoint_rollups?: Array<Record<string, unknown>>;
  mine_usage_summary?: Record<string, unknown>;
  server_now_ms?: number;
}

/** Shared Observatory type `ObsNormalizedSnapshot`. */
export interface ObsNormalizedSnapshot {
  models: ObsModel[];
  buckets: ObsQuotaBucket[];
  switchPlan: ObsSwitchRec[];
  usage: ObsUsageSummary;
  usageByModel: Map<string, ObsModelUsageRow>;
  usageByBucket: Map<string, ObsModelUsageRow & { lastModel: string }>;
  agentsByModel: Map<string, string[]>;
  agents: ObsAgentRef[];
  slotRollups: ObsCmdSlotRollup[];
  endpointRollups: ObsEndpointRollup[];
  mineUsageSummary: ObsMineUsageSummary | null;
  defaultModel: string;
  configSource: string;
  selectedModelId: string;
  nowMs: number;
  storeKey: string;
  activeStoreId: string;
}

/** Shared Observatory type `ObsMountRef`. */
export interface ObsMountRef {
  body: HTMLElement;
  pane?: TmuxPane;
  ctx?: TmuxWidgetContext;
}

/** Shared Observatory type `ObsUiState`. */
export interface ObsUiState {
  activeView: ObsViewKind;
  selectedChips: string[];
  query: string;
  groupBy: ObsGroupDim[];
  sortBy: ObsSortSpec[];
  paused: boolean;
  backendsOpen: boolean;
  totalModels: number;
  bucketOpen: Map<string, boolean>;
  bucketOpenRev: number;
  bucketOpenHydratedFor: string;
  starredModels: Set<string>;
  starredHydratedFor: string;
  visibleBucketKeys: string[];
  rowOpen: Set<string>;
  visibleRowKeys: string[];
  statusDetailOpen: Set<string>;
  slotOpenKeys: Set<string>;
  refreshing: boolean;
  switchingKeys: Set<string>;
  advisorOverrides: Map<string, string>;
  cachedRaw: ObsStoreState | null;
  lastStoreKey: string;
  lastLiveAtMs: number;
  historyByBucket: Map<string, ObsQuotaSample[]>;
  historyStoreKey: string;
  historyFetchedAtMs: number;
  historyRev: number;
  historyInFlight: boolean;
  urlHydrated: boolean;
  mobileAdvisorExpanded: boolean;
  mobileFiltersOpen: boolean;
  lastMount: ObsMountRef | null;
}

/** Shared Observatory type `ModelsImpApi`. */
export interface ModelsImpApi extends ImpApi {
  fmtNumber?: (value: unknown, opts?: Intl.NumberFormatOptions) => string;
  fmtCompact?: (value: unknown) => string;
  fmtPct?: (value: unknown, digits?: number) => string;
  fmtRelTime?: (ms: number | null | undefined, nowMs?: number) => string;
}

/** Shared Observatory type `ObsLocalUsageSummary`. */
export interface ObsLocalUsageSummary {
  requests: number;
  totalTokens: number;
  uncachedInputTokens: number;
  cachedTokens: number;
  thoughtTokens: number;
  outputTokens: number;
  nonCachedTokens: number;
  errors429: number;
  errors429Tracked: boolean;
  estWeightedUnits: number | null;
  weightedUnitLabel?: string | null;
  agents: string[];
}

/** Shared Observatory type `ObsStatusSummary`. */
export interface ObsStatusSummary {
  label: string;
  shortLabel: string;
  tone: 'is-live' | 'is-warn' | 'is-bad' | '';
  title: string;
}

/** Shared Observatory type `ObsUsageLineSpec`. */
export interface ObsUsageLineSpec {
  scope: 'Mine' | 'All';
  window: '1h' | '24h';
  requests?: number | null;
  rpm?: number | null;
  totalTokens?: number | null;
  estWeightedUnits?: number | null;
  weightedUnitLabel?: string | null;
  cap429Pct?: number | null;
  user429Pct?: number | null;
  unavailableText?: string | null;
}

/** Shared Observatory type `ObsUsageSubtotalSpec`. */
export interface ObsUsageSubtotalSpec {
  mine1hReqs: number;
  mine24hReqs: number;
  mine24hTok?: number | null;
  all1hReqs?: number | null;
}

/** Shared Observatory type `ObsModelsDataApi`. */
export interface ObsModelsDataApi {
  uiState: ObsUiState;
  DEFAULT_GROUP_BY: ObsGroupDim[];
  DEFAULT_SORT: ObsSortSpec[];
  GROUP_BY_META: Array<{ dim: ObsGroupDim; label: string }>;
  SORT_KEY_META: Array<{ key: ObsSortKey; label: string; defaultDir: ObsSortDir }>;
  asStr: (v: unknown, fb?: string) => string;
  asNum: (v: unknown) => number | null;
  fmtCompact: (n: number | null | undefined) => string;
  fmtPct: (n: number | null | undefined, digits?: number) => string;
  fmtDurationMs: (ms: number) => string;
  fmtResetPt: (resetTimeMs: number | null | undefined) => string;
  fmtResetText: (b: ObsQuotaBucket | undefined, m?: ObsModel) => string;
  fmtAgeMs: (tsMs: number) => string;
  statusTone: (status: string) => 'is-live' | 'is-warn' | 'is-bad' | '';
  isUnavailableStatus: (status: string) => boolean;
  describeUnavailableStatus: (m: ObsModel) => ObsStatusSummary;
  isIssueStatus: (m: ObsModel, nowMs: number) => boolean;
  isLowOrIssueModel: (m: ObsModel, bucket: ObsQuotaBucket | undefined, nowMs: number) => boolean;
  isFiniteLowQuotaModel: (m: ObsModel, bucket: ObsQuotaBucket | undefined) => boolean;
  effectiveDisjoint5xxPct: (m: ObsModel) => number;
  effectiveCapacity429Pct: (m: ObsModel) => number | null;
  resolveSelectedModelId: (snap: ObsNormalizedSnapshot) => string;
  resolveBucketSurfaceTotals: (b: ObsQuotaBucket, surfaceOrEndpoint: string) => ObsAllUsersWindow | null;
  barColor: (remPct: number | null, noLimit: boolean) => string;
  readModelsUrlParams: () => void;
  syncModelsUrlParams: () => void;
  resetModelFilters: () => void;
  hydrateBucketOpen: (storeKey: string) => void;
  setBucketOpen: (key: string, open: boolean, opts?: { persist?: boolean; bumpRev?: boolean }) => void;
  setManyBucketsOpen: (keys: string[], open: boolean, opts?: { persist?: boolean }) => void;
  setRowOpen: (key: string, open: boolean) => void;
  setManyRowsOpen: (keys: string[], open: boolean) => void;
  hydrateStarredModels: (storeKey: string) => void;
  toggleStarModel: (modelId: string) => void;
  isStarredModel: (modelId: string) => boolean;
  toggleSortKey: (key: ObsSortKey, makePrimary?: boolean) => void;
  resetSortOrder: () => void;
  resolveBucketForModel: (
    m: ObsModel,
    bucketByKey: Map<string, ObsQuotaBucket>,
    bucketById: Map<string, ObsQuotaBucket>,
  ) => ObsQuotaBucket | undefined;
  resolveModelForBucket: (m: ObsModel, b: ObsQuotaBucket | undefined, nowMs: number) => ObsModel;
  resolveLocalUsage: (m: ObsModel, snap: ObsNormalizedSnapshot) => ObsLocalUsageSummary;
  resolveMineVsAllInput: (
    m: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    snap: ObsNormalizedSnapshot,
    opts?: {
      mine1h?: ObsUsageWindowCounts | null;
      mine24h?: ObsUsageWindowCounts | null;
      mineAll?: ObsUsageWindowCounts | null;
      scopeNote?: string;
      compact?: boolean;
    },
  ) => ObsMineVsAllInput;
  fmtRpm: (n: number | null | undefined) => string;
  formatUsageLabel: (spec: Pick<ObsUsageLineSpec, 'scope' | 'window'>) => string;
  formatUsageValue: (spec: ObsUsageLineSpec) => string;
  formatUsageLine: (spec: ObsUsageLineSpec) => string;
  formatUsageSubtotal: (spec: ObsUsageSubtotalSpec) => string;
  buildMineVsAllTable: (input: ObsMineVsAllInput) => HTMLElement;
  deriveGuardrail24hTotals: (
    gb: ObsGuardrailBounds | null | undefined,
  ) => { reqs24h: number; tokens24h: number; nonCachedTokens24h: number | null } | null;
  resolveQuotaRegime: (m: ObsModel | undefined, b?: ObsQuotaBucket) => ObsQuotaRegime;
  openUsageQuota: (opts?: ObsUsageQuotaDeepLinkOpts, ctx?: TmuxWidgetContext) => Promise<void>;
  openModelAgents: (modelId?: string, ctx?: TmuxWidgetContext) => Promise<void>;
  expandAndScrollModel: (modelId: string) => void;
  effectiveProvider: (m: ObsModel | undefined, b?: ObsQuotaBucket) => string;
  normalizeSnapshot: (raw: ObsStoreState) => ObsNormalizedSnapshot;
  groupAndFilterSections: (snap: ObsNormalizedSnapshot) => ObsModelGroup[];
  rerenderCurrent: () => void;
  setRenderFn: (fn: (body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext) => void) => void;
}

/** Shared Observatory type `ObsModelsUiPrimitives`. */
export interface ObsModelsUiPrimitives {
  mkBtn: (label: string, onClick: (e?: MouseEvent) => void, cls?: string, disabled?: boolean) => HTMLElement;
  mkStatus: (label: string, cls?: string, titleText?: string, dot?: boolean) => HTMLElement;
  renderSparklineSvg: (
    samples: ObsQuotaSample[],
    fallbackPct: number | null,
    noLimit: boolean,
    muted?: boolean,
  ) => SVGSVGElement;
}

/** Shared Observatory type `ObsModelsAdvisorApi`. */
export interface ObsModelsAdvisorApi {
  fetchQuotaHistory: (force?: boolean) => Promise<void>;
  buildHeader: (snap: ObsNormalizedSnapshot) => HTMLElement;
  buildSwitchAdvisor: (snap: ObsNormalizedSnapshot, ctx?: TmuxWidgetContext) => HTMLElement;
  buildViewTabs: (snap: ObsNormalizedSnapshot) => HTMLElement;
  buildSlotsView: (snap: ObsNormalizedSnapshot, ctx?: TmuxWidgetContext) => HTMLElement;
  buildSurfacesView: (snap: ObsNormalizedSnapshot) => HTMLElement;
}

/** Shared Observatory type `ObsModelsExplorerApi`. */
export interface ObsModelsExplorerApi {
  buildToolbar: (snap: ObsNormalizedSnapshot) => HTMLElement;
  buildSectionCard: (grp: ObsModelGroup, snap: ObsNormalizedSnapshot) => HTMLElement;
  patchRootInPlace: (root: HTMLElement, nextSections: HTMLElement[], toolbarEl: HTMLElement) => void;
  onInspectModel?: (modelId: string, model?: ObsModel) => void;
}
