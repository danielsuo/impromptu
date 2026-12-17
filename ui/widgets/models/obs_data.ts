import {
  fmtCompact as fmtCompactCore,
  fmtElapsedMs,
  fmtPct as fmtPctCore,
  resolveQuotaRegime as resolveQuotaRegimeCore,
} from '@imp/components';
import type {
  ModelsImpApi,
  ObsAgentRef,
  ObsAggregateSample,
  ObsAllUsersWindow,
  ObsCmdSlotRollup,
  ObsEndpointInfo,
  ObsEndpointRollup,
  ObsGroupDim,
  ObsGuardrailBounds,
  ObsGuardrailPeak24h,
  ObsGuardrailPoint,
  ObsGuardrailRateBounds,
  ObsLocalUsageSummary,
  ObsMineUsageSummary,
  ObsMineVsAllInput,
  ObsModel,
  ObsModelUsageRow,
  ObsModelsDataApi,
  ObsMyUsage,
  ObsMyUsageEndpointWindow,
  ObsNormalizedSnapshot,
  ObsProbeItem,
  ObsQuotaBucket,
  ObsQuotaRegime,
  ObsSortDir,
  ObsSortKey,
  ObsSortSpec,
  ObsStatusSummary,
  ObsStoreState,
  ObsSwitchRec,
  ObsUiState,
  ObsUsageLineSpec,
  ObsUsageQuotaDeepLinkOpts,
  ObsUsageSubtotalSpec,
  ObsUsageWindowCounts,
  ObsViewKind,
} from './obs_types';

/** Registers the Models & Quota Observatory data and state normalizer. */
export function initObsData(): void {
  const I = (): ModelsImpApi => window.IMP! as ModelsImpApi;

  const VALID_CHIPS = new Set(['starred', 'in_use', 'in_config', 'low_headroom']);
  const VALID_VIEWS = new Set<ObsViewKind>(['models', 'slots', 'surfaces']);
  const VALID_GROUP_DIMS = new Set<ObsGroupDim>(['bucket', 'provider', 'status', 'surface', 'scope', 'slot', 'regime', 'flat']);
  const VALID_SORT_KEYS = new Set<ObsSortKey>(['size', 'quota', 'reset', 'burn', 'usage', 'agents', 'status', 'name']);

  const DEFAULT_GROUP_BY: ObsGroupDim[] = ['flat'];
  const DEFAULT_SORT: ObsSortSpec[] = [
    { key: 'status', dir: 'desc' },
    { key: 'size', dir: 'desc' },
    { key: 'quota', dir: 'desc' },
    { key: 'reset', dir: 'asc' },
  ];

  const SORT_KEY_META: Array<{ key: ObsSortKey; label: string; defaultDir: ObsSortDir }> = [
    { key: 'name', label: 'Name', defaultDir: 'asc' },
    { key: 'usage', label: 'Mine 24h', defaultDir: 'desc' },
    { key: 'quota', label: 'Headroom', defaultDir: 'desc' },
    { key: 'agents', label: 'Active Agents', defaultDir: 'desc' },
    { key: 'status', label: 'Status', defaultDir: 'desc' },
    { key: 'size', label: 'Size', defaultDir: 'desc' },
    { key: 'reset', label: 'Reset', defaultDir: 'asc' },
    { key: 'burn', label: 'Burn', defaultDir: 'desc' },
  ];

  const GROUP_BY_META: Array<{ dim: ObsGroupDim; label: string }> = [
    { dim: 'flat', label: 'None' },
    { dim: 'bucket', label: 'Pool' },
    { dim: 'slot', label: 'Slot' },
    { dim: 'provider', label: 'Provider' },
    { dim: 'regime', label: 'Regime' },
    { dim: 'status', label: 'Live Status' },
    { dim: 'surface', label: 'Surface / Env' },
    { dim: 'scope', label: 'Sharing Scope' },
  ];

  const uiState: ObsUiState = {
    activeView: 'models',
    selectedChips: [],
    query: '',
    groupBy: [...DEFAULT_GROUP_BY],
    sortBy: DEFAULT_SORT.map((s) => ({ ...s })),
    paused: false,
    backendsOpen: false,
    totalModels: 0,
    bucketOpen: new Map(),
    bucketOpenRev: 0,
    bucketOpenHydratedFor: '',
    starredModels: new Set(),
    starredHydratedFor: '',
    visibleBucketKeys: [],
    rowOpen: new Set(),
    visibleRowKeys: [],
    statusDetailOpen: new Set(),
    slotOpenKeys: new Set(),
    refreshing: false,
    switchingKeys: new Set(),
    advisorOverrides: new Map(),
    cachedRaw: null,
    lastStoreKey: '',
    lastLiveAtMs: 0,
    historyByBucket: new Map(),
    historyStoreKey: '',
    historyFetchedAtMs: 0,
    historyRev: 0,
    historyInFlight: false,
    urlHydrated: false,
    mobileAdvisorExpanded: false,
    mobileFiltersOpen: false,
    lastMount: null,
  };

  let renderFn: ((body: HTMLElement, pane?: TmuxPane, ctx?: TmuxWidgetContext) => void) | null = null;

  function asStr(v: unknown, fb = ''): string {
    return typeof v === 'string' ? v.trim() : v == null ? fb : String(v).trim();
  }

  function asNum(v: unknown): number | null {
    if (typeof v === 'number' && Number.isFinite(v)) return v;
    if (typeof v === 'string' && v.trim()) {
      const n = Number(v);
      return Number.isFinite(n) ? n : null;
    }
    return null;
  }

  function asStrList(v: unknown): string[] {
    if (!Array.isArray(v)) return [];
    const out: string[] = [];
    for (const item of v) {
      const s = asStr(item);
      if (s && !out.includes(s)) out.push(s);
    }
    return out;
  }

  function fmtCompact(n: number | null | undefined): string {
    return fmtCompactCore(n != null && Number.isFinite(n) ? n : 0);
  }

  function fmtPct(n: number | null | undefined, digits = 1): string {
    return fmtPctCore(n != null && Number.isFinite(n) ? n : 0, digits);
  }

  const fmtDurationMs = fmtElapsedMs;

  const PT_RESET_FMT = (() => {
    try {
      return typeof Intl !== 'undefined' && typeof Intl.DateTimeFormat === 'function'
        ? new Intl.DateTimeFormat('en-US', {
            timeZone: 'America/Los_Angeles',
            hour: '2-digit',
            minute: '2-digit',
            hour12: false,
          })
        : null;
    } catch {
      return null;
    }
  })();

  function fmtResetPt(resetTimeMs: number | null | undefined): string {
    if (resetTimeMs == null || !Number.isFinite(resetTimeMs) || resetTimeMs <= 0) return '';
    try {
      const s = PT_RESET_FMT
        ? PT_RESET_FMT.format(new Date(resetTimeMs))
        : new Date(resetTimeMs).toISOString().slice(11, 16);
      return `${s} PT`;
    } catch {
      return '';
    }
  }

  function fmtResetText(b: ObsQuotaBucket | undefined, m?: ObsModel): string {
    if (m?.noLimit || b?.noLimit) return 'No reset limit';
    if (!b) return '—';
    const pt = fmtResetPt(b.resetTimeMs);
    if (b.resetInMs != null && b.resetInMs > 0) {
      return pt ? `Resets in ${fmtDurationMs(b.resetInMs)} · ${pt}` : `Resets in ${fmtDurationMs(b.resetInMs)}`;
    }
    if (pt) return `Resets ${pt}`;
    return '—';
  }

  function fmtAgeMs(tsMs: number): string {
    const rel = I()?.fmtRelTime || I()?.relTime;
    if (typeof rel === 'function' && tsMs > 0) return rel(tsMs);
    return 'just now';
  }

  const UNAVAILABLE_STATUSES = new Set([
    'exhausted',
    '429_exhausted',
    '429',
    'dead',
    'error',
    'unavailable',
    'no_access',
    'non_agent',
    'excluded',
    'deprecated',
    'unsupported',
  ]);
  const INTENTIONAL_EXCLUSION_STATUSES = new Set(['non_agent', 'excluded', 'deprecated']);

  function isUnavailableStatus(status: string): boolean {
    return UNAVAILABLE_STATUSES.has(status.trim().toLowerCase());
  }

  function shortModalityTag(modelId: string): string {
    const id = modelId.toLowerCase();
    if (id.includes('image') || id.includes('gempix') || id.includes('nano-banana')) return 'image';
    if (id.includes('-tts')) return 'TTS';
    if (id.includes('transcribe')) return 'transcribe';
    if (id.includes('embedding')) return 'embedding';
    if (id.includes('live')) return 'live audio';
    if (id.includes('tab_')) return 'tab';
    if (id.includes('omni')) return 'omni';
    return 'modality';
  }

  function describeUnavailableStatus(m: ObsModel): ObsStatusSummary {
    const stLow = m.status.trim().toLowerCase();
    const raw = (m.lastError || m.probeDetail || '').trim();
    const low = raw.toLowerCase();
    const title = raw || `Status: ${m.status}`;

    if (m.blocked) {
      return { label: 'Blocked', shortLabel: 'Blocked', tone: 'is-bad', title };
    }
    if (stLow === 'non_agent' || low.includes('non-agent') || low.includes('modality-specific')) {
      const mod = shortModalityTag(m.id);
      return { label: `Non-agent · ${mod}`, shortLabel: 'Non-agent', tone: '', title };
    }
    if (
      stLow === 'excluded' ||
      stLow === 'deprecated' ||
      low.startsWith('dropped fallback') ||
      low.includes('experiment arm') ||
      low.includes('denylisted')
    ) {
      if (low.startsWith('dropped fallback ->') || low.startsWith('dropped fallback →')) {
        const fb = raw.replace(/^dropped fallback\s*(?:->|→)\s*/i, '').trim();
        return {
          label: fb ? `Dropped · → ${fb}` : 'Dropped fallback',
          shortLabel: 'Dropped',
          tone: 'is-warn',
          title,
        };
      }
      if (low.includes('experiment arm') || low.includes('denylisted')) {
        return { label: 'Excluded · exp arm', shortLabel: 'Excluded', tone: 'is-warn', title };
      }
      return { label: 'Excluded', shortLabel: 'Excluded', tone: 'is-warn', title };
    }
    if (
      stLow === 'unsupported' ||
      low.includes('http 400') ||
      low.includes('endpoint mismatch') ||
      low.includes('harness binary missing')
    ) {
      if (low.includes('harness binary missing')) {
        return { label: 'Unsupported · missing CLI', shortLabel: 'Missing CLI', tone: 'is-bad', title };
      }
      if (low.includes('http 400') || low.includes('endpoint mismatch')) {
        return { label: 'Unsupported · HTTP 400', shortLabel: 'HTTP 400', tone: 'is-bad', title };
      }
      return { label: 'Unsupported', shortLabel: 'Unsupported', tone: 'is-bad', title };
    }
    if (stLow === 'no_access' || low.includes('check-access failed')) {
      return { label: 'No Access', shortLabel: 'No Access', tone: 'is-bad', title };
    }
    if (stLow === 'dead') {
      if (low.includes('retired') || low.includes('shutdown') || low.includes('retiring')) {
        return { label: 'Dead · retired', shortLabel: 'Dead', tone: 'is-bad', title };
      }
      return { label: 'Dead', shortLabel: 'Dead', tone: 'is-bad', title };
    }
    const trimmed = raw ? (raw.length > 32 ? `${raw.slice(0, 31)}…` : raw) : '';
    return {
      label: trimmed ? `Unavailable · ${trimmed}` : 'Unavailable',
      shortLabel: 'Unavailable',
      tone: 'is-bad',
      title,
    };
  }

  function statusTone(status: string): 'is-live' | 'is-warn' | 'is-bad' | '' {
    const s = status.trim().toLowerCase();
    if (s === 'live' || s === 'healthy' || s === 'ok') return 'is-live';
    if (s === '429_exhausted' || s === '429' || s === 'transient' || s === 'low' || s === 'excluded' || s === 'deprecated') {
      return 'is-warn';
    }
    if (s === 'non_agent' || s === 'unknown') return '';
    if (s === 'exhausted' || s === 'dead' || s === 'error' || s === 'unavailable' || s === 'no_access' || s === 'unsupported') {
      return 'is-bad';
    }
    return '';
  }

  function effectiveDisjoint5xxPct(m: ObsModel): number {
    if (m.aggregateErrors5xxPct != null && Number.isFinite(m.aggregateErrors5xxPct)) {
      return Math.max(0, m.aggregateErrors5xxPct);
    }
    if (
      m.aggregateErrorPct != null &&
      m.aggregateThrottlePct != null &&
      m.aggregateErrorPct > m.aggregateThrottlePct + 0.5
    ) {
      return Math.max(0, m.aggregateErrorPct - m.aggregateThrottlePct);
    }
    return 0;
  }

  function effectiveCapacity429Pct(m: ObsModel): number | null {
    if (m.aggregateCapacity429Pct != null && Number.isFinite(m.aggregateCapacity429Pct)) {
      return m.aggregateCapacity429Pct;
    }
    return m.aggregateThrottlePct;
  }

  function isIssueStatus(m: ObsModel, nowMs: number): boolean {
    const s = m.status.trim().toLowerCase();
    if (m.cooldownUntil != null && m.cooldownUntil > nowMs) return true;
    if (effectiveDisjoint5xxPct(m) >= 1.0) return true;
    if (INTENTIONAL_EXCLUSION_STATUSES.has(s)) return false;
    if (!m.available) return true;
    return (
      s === 'exhausted' ||
      s === '429_exhausted' ||
      s === '429' ||
      s === 'dead' ||
      s === 'error' ||
      s === 'transient' ||
      s === 'no_access' ||
      s === 'unsupported' ||
      s === 'unavailable'
    );
  }

  function isFiniteLowQuotaModel(m: ObsModel, bucket: ObsQuotaBucket | undefined): boolean {
    if (m.noLimit || bucket?.noLimit) return false;
    const rem = bucket ? bucket.remainingPct : m.quotaPct;
    return rem != null && rem <= 15;
  }

  function isLowOrIssueModel(m: ObsModel, bucket: ObsQuotaBucket | undefined, nowMs: number): boolean {
    if (isIssueStatus(m, nowMs)) return true;
    return isFiniteLowQuotaModel(m, bucket);
  }

  function barColor(remPct: number | null, noLimit: boolean): string {
    if (noLimit) return 'var(--ok)';
    if (remPct == null) return 'var(--muted)';
    if (remPct <= 15) return 'var(--bad)';
    if (remPct <= 50) return 'var(--warn)';
    return 'var(--ok)';
  }

  const BASE_ENV_LANES = ['prod', 'daily', 'staging', 'canary', 'dev', 'preview', 'nightly'];
  const envLanesCache = new WeakMap<ObsNormalizedSnapshot, Set<string>>();

  function collectEnvLanes(surfaces: Iterable<string>): Set<string> {
    const lanes = new Set<string>(BASE_ENV_LANES);
    for (const raw of surfaces) {
      const s = raw.trim().toLowerCase();
      const idx = s.indexOf(':');
      if (idx <= 0) continue;
      for (const part of s.slice(idx + 1).split('+')) {
        const p = part.trim();
        if (p && /^[a-z0-9_-]+$/.test(p)) lanes.add(p);
      }
    }
    return lanes;
  }

  function splitEnvLanePrefix(id: string, lanes: ReadonlySet<string>): [string, string] | null {
    const slash = id.indexOf('/');
    if (slash <= 0 || slash === id.length - 1) return null;
    const head = id.slice(0, slash).toLowerCase();
    return lanes.has(head) ? [head, id.slice(slash + 1)] : null;
  }

  function effectiveProvider(m: ObsModel | undefined, b?: ObsQuotaBucket): string {
    const rawProv = (b?.provider || m?.provider || 'configured').trim();
    const rawSurf = (b?.surface || m?.surface || '').trim();
    const lowProv = rawProv.toLowerCase();
    const lowSurf = rawSurf.toLowerCase();
    const colon = lowSurf.indexOf(':');
    if (colon > 0) {
      const surfBase = lowSurf.slice(0, colon);
      if (
        surfBase === lowProv ||
        lowProv === 'configured' ||
        lowProv.startsWith(`${surfBase}:`) ||
        (Boolean(b?.surface) && !b?.provider)
      ) {
        return rawSurf;
      }
    }
    return rawProv;
  }

  function readModelsUrlParams(): void {
    if (uiState.urlHydrated) return;
    uiState.urlHydrated = true;
    try {
      const sp = new URLSearchParams(window.location.search);
      const vk = asStr(sp.get('mobsView')) as ObsViewKind;
      if (VALID_VIEWS.has(vk)) uiState.activeView = vk;

      const chipsRaw = asStr(sp.get('mobsChips'));
      const chipSet = new Set<string>();
      if (chipsRaw) {
        for (const c of chipsRaw.split(',')) {
          const cid = c.trim();
          if (VALID_CHIPS.has(cid)) chipSet.add(cid);
        }
      }
      const queryParts: string[] = [];
      const q = sp.get('mobsQuery') ?? sp.get('q');
      if (typeof q === 'string' && q.trim()) queryParts.push(q.trim());

      const legacyFk = asStr(sp.get('mobsFilter'));
      if (legacyFk === 'starred') chipSet.add('starred');
      else if (legacyFk === 'in_config') chipSet.add('in_config');
      else if (legacyFk === 'issues') chipSet.add('low_headroom');
      else if (legacyFk === 'live') chipSet.add('in_use');
      else if (legacyFk === 'unthrottled') queryParts.push('regime:unmetered');

      const quoteIfNeeded = (v: string) => (/\s/.test(v) ? `"${v.replace(/"/g, '\\"')}"` : v);
      const legacyProv = asStr(sp.get('mobsProvider'));
      if (legacyProv) queryParts.push(`provider=${quoteIfNeeded(legacyProv)}`);

      const fltRaw = sp.get('mobsFilters');
      if (fltRaw) {
        const parsed = JSON.parse(fltRaw);
        if (Array.isArray(parsed)) {
          for (const item of parsed) {
            if (!item || typeof item !== 'object') continue;
            const rec = item as Record<string, unknown>;
            const col = asStr(rec.col);
            const op = asStr(rec.op) || ':';
            const val = asStr(rec.val);
            if (!col || !val) continue;
            if (col === 'in_config') {
              const isFalse = val.toLowerCase() === 'false';
              const isNegOp = op === '!=' || op === '!~';
              queryParts.push(`${isFalse !== isNegOp ? '-' : ''}in:config`);
            } else {
              const mappedCol = col === 'bucket' ? 'pool' : col;
              const mappedOp = op === '=' ? ':' : op;
              queryParts.push(`${mappedCol}${mappedOp}${quoteIfNeeded(val)}`);
            }
          }
        }
      }

      uiState.selectedChips = Array.from(chipSet);
      uiState.query = queryParts.join(' ');

      const gbRaw = asStr(sp.get('mobsGroupBy'));
      if (gbRaw) {
        const dims = gbRaw
          .split(',')
          .map((d) => d.trim() as ObsGroupDim)
          .filter((d, i, arr) => VALID_GROUP_DIMS.has(d) && arr.indexOf(d) === i);
        if (dims.length > 0) uiState.groupBy = dims.includes('flat') ? ['flat'] : dims;
      }
      const sortRaw = asStr(sp.get('mobsSort'));
      if (sortRaw) {
        const specs: ObsSortSpec[] = [];
        for (const part of sortRaw.split(',')) {
          const [kRaw, dRaw] = part.split(':').map((s) => s.trim());
          const k = kRaw as ObsSortKey;
          if (!VALID_SORT_KEYS.has(k) || specs.some((s) => s.key === k)) continue;
          const meta = SORT_KEY_META.find((m) => m.key === k);
          const dir: ObsSortDir = dRaw === 'asc' || dRaw === 'desc' ? dRaw : (meta?.defaultDir || 'desc');
          specs.push({ key: k, dir });
        }
        if (specs.length > 0) uiState.sortBy = specs;
      }
      const urlModel = asStr(sp.get('model')).trim();
      if (urlModel) {
        uiState.rowOpen.add(urlModel);
        selectedModelIdLocal = urlModel;
      }
      const legacyPane = asStr(sp.get('pane')).trim().toLowerCase();
      if (legacyPane === 'model-detail') {
        const cleanUrl = new URL(window.location.href);
        cleanUrl.searchParams.delete('pane');
        window.history.replaceState(
          null,
          '',
          `${cleanUrl.pathname}${cleanUrl.searchParams.toString() ? `?${cleanUrl.searchParams.toString()}` : ''}${cleanUrl.hash}`,
        );
      } else if (legacyPane === 'model-usage') {
        window.setTimeout(() => {
          void openUsageQuota(urlModel ? { model: urlModel } : {});
        }, 50);
      }
    } catch {
      // Ignore malformed URL query state and stick with safe defaults.
    }
  }

  function syncModelsUrlParams(): void {
    try {
      const url = new URL(window.location.href);
      if (uiState.activeView !== 'models') url.searchParams.set('mobsView', uiState.activeView);
      else url.searchParams.delete('mobsView');

      url.searchParams.delete('mobsFilter');
      url.searchParams.delete('mobsFilters');
      url.searchParams.delete('mobsProvider');

      if (uiState.selectedChips.length > 0) url.searchParams.set('mobsChips', uiState.selectedChips.join(','));
      else url.searchParams.delete('mobsChips');

      if (uiState.query.trim()) url.searchParams.set('mobsQuery', uiState.query.trim());
      else url.searchParams.delete('mobsQuery');

      if (uiState.groupBy.length !== 1 || uiState.groupBy[0] !== DEFAULT_GROUP_BY[0]) {
        url.searchParams.set('mobsGroupBy', uiState.groupBy.join(','));
      } else {
        url.searchParams.delete('mobsGroupBy');
      }

      const sortStr = uiState.sortBy.map((s) => `${s.key}:${s.dir}`).join(',');
      const defStr = DEFAULT_SORT.map((s) => `${s.key}:${s.dir}`).join(',');
      if (sortStr && sortStr !== defStr) url.searchParams.set('mobsSort', sortStr);
      else url.searchParams.delete('mobsSort');

      window.history.replaceState(null, '', url.toString());
    } catch {
      // Ignore history restriction in non-browser harnesses.
    }
  }

  const BUCKET_OPEN_PREFIX = 'imp:mobs:bucketOpen:';

  function bucketStorageKey(storeKey: string): string {
    return `${BUCKET_OPEN_PREFIX}${storeKey || 'default'}`;
  }

  function persistBucketOpen(): void {
    try {
      const openKeys = Array.from(uiState.bucketOpen.entries())
        .filter(([, isOpen]) => isOpen)
        .map(([k]) => k);
      window.localStorage.setItem(bucketStorageKey(uiState.lastStoreKey), JSON.stringify(openKeys));
    } catch {
      // Ignore storage quota / privacy restrictions in sandboxed harnesses.
    }
  }

  function hydrateBucketOpen(storeKey: string): void {
    if (uiState.bucketOpenHydratedFor === storeKey) return;
    uiState.bucketOpenHydratedFor = storeKey;
    uiState.bucketOpen.clear();
    uiState.bucketOpenRev += 1;
    try {
      const raw = window.localStorage.getItem(bucketStorageKey(storeKey));
      if (!raw) return;
      const parsed = JSON.parse(raw);
      if (!Array.isArray(parsed)) return;
      for (const item of parsed) {
        const k = asStr(item);
        if (k) uiState.bucketOpen.set(k, true);
      }
    } catch {
      // Ignore malformed localStorage state and keep all sections collapsed by default.
    }
  }

  function setBucketOpen(
    key: string,
    open: boolean,
    opts?: { persist?: boolean; bumpRev?: boolean },
  ): void {
    if (!key) return;
    if (open) uiState.bucketOpen.set(key, true);
    else uiState.bucketOpen.delete(key);
    if (opts?.bumpRev !== false) uiState.bucketOpenRev += 1;
    if (opts?.persist !== false) persistBucketOpen();
  }

  function setManyBucketsOpen(
    keys: string[],
    open: boolean,
    opts?: { persist?: boolean },
  ): void {
    for (const k of keys) {
      if (!k) continue;
      if (open) uiState.bucketOpen.set(k, true);
      else uiState.bucketOpen.delete(k);
    }
    uiState.bucketOpenRev += 1;
    if (opts?.persist !== false) persistBucketOpen();
  }

  function setRowOpen(key: string, open: boolean): void {
    if (!key) return;
    if (open) uiState.rowOpen.add(key);
    else uiState.rowOpen.delete(key);
  }

  function setManyRowsOpen(keys: string[], open: boolean): void {
    for (const k of keys) {
      if (!k) continue;
      if (open) uiState.rowOpen.add(k);
      else uiState.rowOpen.delete(k);
    }
  }

  const STARRED_PREFIX = 'imp:mobs:starred:';

  function starredStorageKey(storeKey: string): string {
    return `${STARRED_PREFIX}${storeKey || 'default'}`;
  }

  function persistStarredModels(): void {
    try {
      window.localStorage.setItem(starredStorageKey(uiState.lastStoreKey), JSON.stringify(Array.from(uiState.starredModels)));
    } catch {
      // Ignore storage quota / privacy restrictions in sandboxed harnesses.
    }
  }

  function hydrateStarredModels(storeKey: string): void {
    if (uiState.starredHydratedFor === storeKey) return;
    uiState.starredHydratedFor = storeKey;
    uiState.starredModels.clear();
    try {
      const raw = window.localStorage.getItem(starredStorageKey(storeKey));
      if (!raw) return;
      const parsed = JSON.parse(raw);
      if (Array.isArray(parsed)) {
        for (const item of parsed) {
          const id = asStr(item);
          if (id) uiState.starredModels.add(id);
        }
      }
    } catch {
      // Ignore malformed localStorage state.
    }
  }

  function toggleStarModel(modelId: string): void {
    if (!modelId) return;
    if (uiState.starredModels.has(modelId)) uiState.starredModels.delete(modelId);
    else uiState.starredModels.add(modelId);
    persistStarredModels();
  }

  function isStarredModel(modelId: string): boolean {
    return uiState.starredModels.has(modelId);
  }

  function resetModelFilters(): void {
    uiState.selectedChips = [];
    uiState.query = '';
    uiState.groupBy = [...DEFAULT_GROUP_BY];
    uiState.sortBy = DEFAULT_SORT.map((s) => ({ ...s }));
    uiState.rowOpen.clear();
    uiState.bucketOpenHydratedFor = '';
    hydrateBucketOpen(uiState.lastStoreKey);
    syncModelsUrlParams();
  }

  function toggleSortKey(key: ObsSortKey, makePrimary = false): void {
    const idx = uiState.sortBy.findIndex((s) => s.key === key);
    if (makePrimary) {
      const meta = SORT_KEY_META.find((m) => m.key === key);
      const nextDir: ObsSortDir = idx === 0
        ? (uiState.sortBy[0].dir === 'asc' ? 'desc' : 'asc')
        : (idx > 0 ? uiState.sortBy[idx].dir : (meta?.defaultDir || 'desc'));
      uiState.sortBy = [{ key, dir: nextDir }, ...uiState.sortBy.filter((s) => s.key !== key)];
    } else if (idx >= 0) {
      const cur = uiState.sortBy[idx];
      uiState.sortBy[idx] = { key, dir: cur.dir === 'asc' ? 'desc' : 'asc' };
    } else {
      const meta = SORT_KEY_META.find((m) => m.key === key);
      uiState.sortBy = [...uiState.sortBy, { key, dir: meta?.defaultDir || 'desc' }];
    }
    syncModelsUrlParams();
  }

  function resetSortOrder(): void {
    uiState.sortBy = DEFAULT_SORT.map((s) => ({ ...s }));
    syncModelsUrlParams();
  }

  function formatWeights(raw: unknown): string {
    if (!raw || typeof raw !== 'object') return '';
    return Object.entries(raw as Record<string, unknown>)
      .filter(([, val]) => typeof val === 'number' || typeof val === 'string')
      .slice(0, 4)
      .map(([k, val]) => `${k}:${val}`)
      .join(' · ');
  }

  function normUsageWindow(v: unknown, winMins?: number): ObsUsageWindowCounts {
    const o = (v && typeof v === 'object' ? v : {}) as Record<string, unknown>;
    const reqs = asNum(o.requests) ?? 0;
    const err429 = asNum(o.errors_429) ?? 0;
    const rawRpm = asNum(o.rpm);
    const rawThrot = asNum(o.throttle_pct);
    const errors429Tracked = typeof o.errors_429_tracked === 'boolean' ? o.errors_429_tracked : true;
    return {
      requests: reqs,
      errors429: err429,
      errors429Tracked,
      estWeightedUnits: asNum(o.est_weighted_units),
      weightedUnitLabel: asStr(o.weighted_unit_label) || null,
      rpm: rawRpm != null ? rawRpm : (winMins && winMins > 0 ? Math.round((reqs / winMins) * 100) / 100 : null),
      throttlePct: rawThrot != null ? rawThrot : (reqs > 0 ? Math.round((err429 / reqs) * 10000) / 100 : 0),
      tokensIn: asNum(o.tokens_in) ?? 0,
      tokensCached: asNum(o.tokens_cached) ?? 0,
      tokensOut: asNum(o.tokens_out) ?? 0,
      tokensThought: asNum(o.tokens_thought) ?? 0,
      nonCachedTokens: asNum(o.non_cached_tokens) ?? 0,
      totalTokens: asNum(o.total_tokens) ?? 0,
    };
  }

  function normSourceLinks(raw: unknown): ImpSourceLink[] {
    if (!Array.isArray(raw)) return [];
    const out: ImpSourceLink[] = [];
    for (const item of raw) {
      if (!item || typeof item !== 'object') continue;
      const o = item as Record<string, unknown>;
      const label = asStr(o.label);
      const kind = asStr(o.kind) || 'src';
      const url = asStr(o.url) || null;
      const path = asStr(o.path) || null;
      if (!label && !url && !path) continue;
      out.push({
        label: label || url || path || 'Source',
        kind,
        url,
        path,
        detail: asStr(o.detail) || null,
        surface: asStr(o.surface) || null,
      });
    }
    return out;
  }

  function normalizeModel(raw: ModelCatalogItem | string, nowMs: number): ObsModel {
    if (typeof raw === 'string') {
      const id = raw.trim();
      return {
        id, slug: id, displayName: id, provider: id.includes('/') ? id.split('/')[0] : 'configured',
        surface: '', surfaces: [], bucketKey: '', bucketId: '', buckets: [], status: 'unknown', available: true, blocked: false,
        inConfig: true, noLimit: false, sheddable: false, quotaPct: null, cooldownUntil: null, lastError: '', probeDetail: '',
        latencyMs: null, maxTokens: null, maxOutputTokens: null, costShorthand: '', costSummary: '',
        weightsText: '', aliases: [], rewrites: [], droppedFrom: [], probes: [], endpoints: [],
        aggregateReqs1h: null, aggregateRpm: null, aggregateThrottled1h: null, aggregateThrottlePct: null,
        aggregateErrorPct: null, aggregateScope: '', aggregateSamples: [],
        slotFamily: '', slotLabel: '', slotTier: '', servingPath: '', myUsage: null, sourceLinks: [],
      };
    }
    const r = raw as unknown as Record<string, unknown>;
    const meta = (r.meta && typeof r.meta === 'object' ? r.meta : {}) as Record<string, unknown>;
    const id = asStr(r.slug) || asStr(r.id) || asStr(r.name);
    const provider = asStr(r.provider) || asStr(r.backend) || (id.includes('/') ? id.split('/')[0] : 'configured');
    const bucketId = asStr(r.bucket_id);
    const rawBucketKey = asStr(r.bucket_key) || asStr(meta.bucket_key);
    const surface = asStr(r.surface) || asStr(meta.surface);
    const bucketKey = rawBucketKey
      || (bucketId.startsWith(`${provider}:`) ? bucketId : '')
      || (surface && bucketId
        ? (surface.startsWith(`${provider}:`) || surface === provider
          ? `${surface}:${bucketId}`
          : `${provider}:${surface}:${bucketId}`)
        : '')
      || (bucketId ? `${provider}:${bucketId}` : '');
    const buckets = asStrList(r.buckets ?? meta.buckets);
    if (bucketKey && !buckets.includes(bucketKey)) buckets.unshift(bucketKey);
    const surfaces = asStrList(r.surfaces ?? meta.surfaces);
    if (surface && !surfaces.includes(surface)) surfaces.unshift(surface);
    const cooldownUntil = asNum(r.cooldown_until);
    let status = asStr(r.status) || 'unknown';
    const stLower = status.toLowerCase();
    if (
      cooldownUntil != null &&
      cooldownUntil > nowMs &&
      !['dead', 'non_agent', 'excluded', 'deprecated', 'unsupported'].includes(stLower)
    ) {
      status = '429_exhausted';
    }
    const available = typeof r.available === 'boolean' ? r.available : !isUnavailableStatus(status);
    const metering = asStr(r.metering) || asStr(meta.metering);
    const noLimit = Boolean(r.no_limit) || metering.toUpperCase() === 'NO_LIMIT' || bucketId.toLowerCase() === 'internal';
    const rawProbes = Array.isArray(r.probes) ? r.probes : Array.isArray(meta.probes) ? meta.probes : [];
    const probes: ObsProbeItem[] = rawProbes
      .filter((p): p is Record<string, unknown> => Boolean(p && typeof p === 'object'))
      .map((po) => ({
        target: asStr(po.target) || asStr(po.env_or_target) || 'default',
        status: asStr(po.status) || status,
        httpStatus: asNum(po.http_status),
        latencyMs: asNum(po.latency_ms),
        detail: asStr(po.detail),
        probedAtMs: asNum(po.probed_at_ms),
      }));
    const rawEndpoints = Array.isArray(r.endpoints) ? r.endpoints : Array.isArray(meta.endpoints) ? meta.endpoints : [];
    const endpoints: ObsEndpointInfo[] = rawEndpoints
      .filter((e): e is Record<string, unknown> => Boolean(e && typeof e === 'object'))
      .map((eo) => ({
        surface: asStr(eo.surface),
        url: asStr(eo.url),
        transport: asStr(eo.transport),
        project: asStr(eo.project),
        targetId: asStr(eo.target_id),
        backingModel: asStr(eo.backing_model),
        servingPath: asStr(eo.serving_path),
        configPath: asStr(eo.config_path),
        configLine: asNum(eo.config_line),
        configUrl: asStr(eo.config_url),
        status: asStr(eo.status),
        detail: asStr(eo.detail),
      }));
    const latencyMs = probes.find((p) => p.latencyMs != null)?.latencyMs ?? asNum(r.latency_ms) ?? asNum(meta.latency_ms);
    const weightsText = formatWeights(r.cost_weights ?? meta.cost_weights) || asStr(r.quota_formula) || asStr(meta.quota_formula);
    const rawAggSamples = Array.isArray(r.aggregate_samples)
      ? r.aggregate_samples
      : Array.isArray(meta.aggregate_samples)
        ? meta.aggregate_samples
        : [];
    const aggregateSamples: ObsAggregateSample[] = rawAggSamples
      .filter((s): s is Record<string, unknown> => Boolean(s && typeof s === 'object'))
      .map((so) => ({
        surface: asStr(so.surface),
        reqs1h: asNum(so.reqs_1h) ?? 0,
        rpm: asNum(so.rpm) ?? 0,
        throttled1h: asNum(so.throttled_1h) ?? 0,
        errors1h: asNum(so.errors_1h) ?? 0,
        throttlePct: asNum(so.throttle_pct) ?? 0,
        errorPct: asNum(so.error_pct) ?? 0,
        poolLevel: typeof so.pool_level === 'boolean' ? so.pool_level : false,
        capacity429_1h: asNum(so.capacity_429_1h),
        capacity429Pct: asNum(so.capacity_429_pct),
        userQuota429_1h: asNum(so.user_quota_429_1h),
        userQuota429Pct: asNum(so.user_quota_429_pct),
        errors5xx1h: asNum(so.errors_5xx_1h),
        errors5xxPct: asNum(so.errors_5xx_pct),
        reqs24h: asNum(so.reqs_24h),
        tokens24h: asNum(so.tokens_24h),
        nonCachedTokens24h: asNum(so.non_cached_tokens_24h),
      }));
    const aggMeta = (r.aggregate && typeof r.aggregate === 'object'
      ? r.aggregate
      : meta.aggregate && typeof meta.aggregate === 'object'
        ? meta.aggregate
        : null) as Record<string, unknown> | null;
    const rawMyUsage = (r.my_usage && typeof r.my_usage === 'object' ? r.my_usage : meta.my_usage && typeof meta.my_usage === 'object' ? meta.my_usage : null) as Record<string, unknown> | null;
    let myUsage: ObsMyUsage | null = null;
    if (rawMyUsage) {
      const epMap: Record<string, ObsMyUsageEndpointWindow> = {};
      const rawEps = (rawMyUsage.endpoints && typeof rawMyUsage.endpoints === 'object' ? rawMyUsage.endpoints : {}) as Record<string, unknown>;
      for (const [ek, ev] of Object.entries(rawEps)) {
        if (!ev || typeof ev !== 'object') continue;
        const eo = ev as Record<string, unknown>;
        epMap[ek] = {
          w1h: normUsageWindow(eo.w1h, 60),
          w24h: normUsageWindow(eo.w24h, 1440),
          wall: normUsageWindow(eo.wall),
          lastUsedMs: asNum(eo.last_used_ms),
          activeAgents: asStrList(eo.active_agents),
        };
      }
      myUsage = {
        scope: asStr(rawMyUsage.scope) || 'mine',
        source: asStr(rawMyUsage.source) || 'collector',
        endpoint: asStr(rawMyUsage.endpoint),
        w1h: normUsageWindow(rawMyUsage.w1h, 60),
        w24h: normUsageWindow(rawMyUsage.w24h, 1440),
        wall: normUsageWindow(rawMyUsage.wall),
        lastUsedMs: asNum(rawMyUsage.last_used_ms),
        activeAgents: asStrList(rawMyUsage.active_agents),
        endpoints: epMap,
      };
    }
    return {
      id, slug: asStr(r.slug) || id, displayName: asStr(r.display_name) || asStr(r.name) || id,
      provider, surface, surfaces, bucketKey, bucketId, buckets, status, available,
      blocked: Boolean(r.blocked || meta.blocked), inConfig: Boolean(r.in_config ?? meta.in_config ?? false),
      noLimit, sheddable: Boolean(r.sheddable ?? meta.sheddable ?? false),
      quotaPct: asNum(r.quota_pct), cooldownUntil, lastError: asStr(r.last_error),
      probeDetail: asStr(r.probe_detail), latencyMs, maxTokens: asNum(r.max_tokens),
      maxOutputTokens: asNum(r.max_output_tokens), costShorthand: asStr(r.cost_shorthand) || asStr(meta.cost_shorthand),
      costSummary: asStr(r.cost_summary) || asStr(meta.cost_summary), weightsText,
      aliases: asStrList(r.aliases ?? meta.aliases), rewrites: asStrList(r.rewrites ?? meta.rewrites),
      droppedFrom: asStrList(r.dropped_from ?? meta.dropped_from), probes, endpoints,
      aggregateReqs1h: asNum(r.aggregate_reqs_1h ?? meta.aggregate_reqs_1h ?? aggMeta?.reqs_1h),
      aggregateRpm: asNum(r.aggregate_rpm ?? meta.aggregate_rpm ?? aggMeta?.rpm),
      aggregateThrottled1h: asNum(r.aggregate_throttled_1h ?? meta.aggregate_throttled_1h ?? aggMeta?.throttled_1h),
      aggregateThrottlePct: asNum(r.aggregate_throttle_pct ?? meta.aggregate_throttle_pct ?? aggMeta?.throttle_pct),
      aggregateErrorPct: asNum(r.aggregate_error_pct ?? meta.aggregate_error_pct ?? aggMeta?.error_pct),
      aggregatePoolLevel: Boolean(r.aggregate_pool_level ?? meta.aggregate_pool_level ?? aggMeta?.pool_level ?? false),
      aggregateCapacity429_1h: asNum(r.aggregate_capacity_429_1h ?? meta.aggregate_capacity_429_1h ?? aggMeta?.capacity_429_1h),
      aggregateCapacity429Pct: asNum(r.aggregate_capacity_429_pct ?? meta.aggregate_capacity_429_pct ?? aggMeta?.capacity_429_pct),
      aggregateUserQuota429_1h: asNum(r.aggregate_user_quota_429_1h ?? meta.aggregate_user_quota_429_1h ?? aggMeta?.user_quota_429_1h),
      aggregateUserQuota429Pct: asNum(r.aggregate_user_quota_429_pct ?? meta.aggregate_user_quota_429_pct ?? aggMeta?.user_quota_429_pct),
      aggregateErrors5xx1h: asNum(r.aggregate_errors_5xx_1h ?? meta.aggregate_errors_5xx_1h ?? aggMeta?.errors_5xx_1h),
      aggregateErrors5xxPct: asNum(r.aggregate_errors_5xx_pct ?? meta.aggregate_errors_5xx_pct ?? aggMeta?.errors_5xx_pct),
      aggregateReqs24h: asNum(r.aggregate_reqs_24h ?? meta.aggregate_reqs_24h ?? aggMeta?.reqs_24h),
      aggregateTokens24h: asNum(r.aggregate_tokens_24h ?? meta.aggregate_tokens_24h ?? aggMeta?.tokens_24h),
      aggregateNonCachedTokens24h: asNum(r.aggregate_non_cached_tokens_24h ?? meta.aggregate_non_cached_tokens_24h ?? aggMeta?.non_cached_tokens_24h),
      aggregateScope: asStr(r.aggregate_scope) || asStr(meta.aggregate_scope),
      aggregateSamples,
      configSource: asStr(r.config_source) || asStr(meta.config_source) || endpoints.find((ep) => ep.configPath)?.configPath || '',
      rpmLimit: asNum(r.rpm_limit ?? meta.rpm_limit),
      tpmLimit: asNum(r.tpm_limit ?? meta.tpm_limit),
      tier: asStr(r.tier ?? meta.tier),
      flagsSummary: asStr(r.flags_summary ?? meta.flags_summary),
      runtimeMode: asStr(r.runtime_mode ?? meta.runtime_mode),
      interactive:
        typeof r.interactive === 'boolean'
          ? r.interactive
          : typeof meta.interactive === 'boolean'
            ? meta.interactive
            : null,
      slotFamily: asStr(r.slot_family) || asStr(meta.slot_family),
      slotLabel: asStr(r.slot_label) || asStr(meta.slot_label),
      slotTier: asStr(r.slot_tier) || asStr(meta.slot_tier),
      servingPath: asStr(r.serving_path) || asStr(meta.serving_path),
      myUsage,
      sourceLinks: normSourceLinks(r.source_links ?? meta.source_links),
      guardrailBounds: normGuardrailBounds(r.guardrail_bounds ?? meta.guardrail_bounds),
    };
  }

  function normGuardrailPoint(v: unknown): ObsGuardrailPoint | null {
    if (!v || typeof v !== 'object') return null;
    const o = v as Record<string, unknown>;
    const tsMs = asNum(o.ts_ms);
    if (tsMs == null) return null;
    return {
      tsMs,
      endpointQps: asNum(o.endpoint_qps) ?? 0,
      overloadErrorRate: asNum(o.overload_error_rate) ?? 0,
      endpointOverloaded: Boolean(o.endpoint_overloaded),
      endpointInputTps: asNum(o.endpoint_input_tps) ?? 0,
      endpointUncachedInputTps: asNum(o.endpoint_uncached_input_tps),
      endpointOutputTps: asNum(o.endpoint_output_tps) ?? 0,
      mineRequests: asNum(o.mine_requests) ?? 0,
      mineQps: asNum(o.mine_qps) ?? 0,
      mineInputTps: asNum(o.mine_input_tps) ?? 0,
      mineUncachedInputTps: asNum(o.mine_uncached_input_tps),
      mineOutputTps: asNum(o.mine_output_tps) ?? 0,
      qpsShare: asNum(o.qps_share) ?? 0,
      inputTpsShare: asNum(o.input_tps_share) ?? 0,
      uncachedInputTpsShare: asNum(o.uncached_input_tps_share),
      outputTpsShare: asNum(o.output_tps_share) ?? 0,
      volumeFloorMet: Boolean(o.volume_floor_met),
      wouldTrigger: Boolean(o.would_trigger),
    };
  }

  function normGuardrailBounds(v: unknown): ObsGuardrailBounds | null {
    if (!v || typeof v !== 'object') return null;
    const o = v as Record<string, unknown>;
    const bRaw = o.bounds && typeof o.bounds === 'object' ? (o.bounds as Record<string, unknown>) : null;
    const pRaw = o.peak_24h && typeof o.peak_24h === 'object' ? (o.peak_24h as Record<string, unknown>) : null;
    const bounds: ObsGuardrailRateBounds | null = bRaw
      ? {
          windowSeconds: asNum(bRaw.window_seconds) ?? 300,
          minEndpointQps: asNum(bRaw.min_endpoint_qps) ?? 0,
          overloadErrorRateThreshold: asNum(bRaw.overload_error_rate_threshold) ?? 0,
          requireEndpointOverload: Boolean(bRaw.require_endpoint_overload),
          minUserRequestsInWindow: asNum(bRaw.min_user_requests_in_window) ?? 0,
          maxQps: asNum(bRaw.max_qps) ?? 0,
          maxQpsShare: asNum(bRaw.max_qps_share) ?? 0,
          maxInputTps: asNum(bRaw.max_input_tps) ?? 0,
          maxInputTpsShare: asNum(bRaw.max_input_tps_share) ?? 0,
          maxOutputTps: asNum(bRaw.max_output_tps) ?? 0,
          maxOutputTpsShare: asNum(bRaw.max_output_tps_share) ?? 0,
          clampHours: asNum(bRaw.clamp_hours) ?? 0,
        }
      : null;
    const peak24h: ObsGuardrailPeak24h | null = pRaw
      ? {
          maxEndpointQps: asNum(pRaw.max_endpoint_qps) ?? 0,
          maxOverloadErrorRate: asNum(pRaw.max_overload_error_rate) ?? 0,
          overloadedBuckets: asNum(pRaw.overloaded_buckets) ?? 0,
          maxMineRequests: asNum(pRaw.max_mine_requests) ?? 0,
          maxMineQps: asNum(pRaw.max_mine_qps) ?? 0,
          maxMineInputTps: asNum(pRaw.max_mine_input_tps) ?? 0,
          maxMineOutputTps: asNum(pRaw.max_mine_output_tps) ?? 0,
          maxQpsShare: asNum(pRaw.max_qps_share) ?? 0,
          maxInputTpsShare: asNum(pRaw.max_input_tps_share) ?? 0,
          maxOutputTpsShare: asNum(pRaw.max_output_tps_share) ?? 0,
          triggeredBuckets: asNum(pRaw.triggered_buckets) ?? 0,
          bucketCount: asNum(pRaw.bucket_count) ?? 0,
        }
      : null;
    const series24h = (Array.isArray(o.series_24h) ? o.series_24h : [])
      .map(normGuardrailPoint)
      .filter((p): p is ObsGuardrailPoint => p != null);
    const tRaw = o.totals_24h && typeof o.totals_24h === 'object' ? (o.totals_24h as Record<string, unknown>) : null;
    const tReqs = tRaw ? asNum(tRaw.reqs_24h) : null;
    const tTok = tRaw ? asNum(tRaw.tokens_24h) : null;
    const totals24h = tReqs != null && tTok != null
      ? {
          reqs24h: tReqs,
          tokens24h: tTok,
          nonCachedTokens24h: tRaw ? asNum(tRaw.non_cached_tokens_24h) : null,
        }
      : null;
    return {
      status: asStr(o.status) || 'unavailable',
      statusDetail: asStr(o.status_detail),
      endpoint: asStr(o.endpoint),
      windowSeconds: asNum(o.window_seconds) ?? 300,
      updatedMs: asNum(o.updated_ms) ?? 0,
      userSource: asStr(o.user_source) || 'unavailable',
      userSourceLabel: asStr(o.user_source_label),
      endpointSource: asStr(o.endpoint_source) || 'unavailable',
      endpointSourceLabel: asStr(o.endpoint_source_label),
      bounds,
      latest: normGuardrailPoint(o.latest),
      peak24h,
      totals24h,
      series24h,
      sourceLinks: normSourceLinks(o.source_links),
    };
  }

  function normAggregateWindow(v: unknown): ObsAllUsersWindow | null {
    if (!v || typeof v !== 'object') return null;
    const o = v as Record<string, unknown>;
    return {
      reqs1h: asNum(o.reqs_1h) ?? 0,
      rpm: asNum(o.rpm) ?? 0,
      throttled1h: asNum(o.throttled_1h) ?? 0,
      errors1h: asNum(o.errors_1h) ?? 0,
      throttlePct: asNum(o.throttle_pct) ?? 0,
      errorPct: asNum(o.error_pct) ?? 0,
      poolLevel: typeof o.pool_level === 'boolean' ? o.pool_level : false,
      capacity429_1h: asNum(o.capacity_429_1h),
      capacity429Pct: asNum(o.capacity_429_pct),
      userQuota429_1h: asNum(o.user_quota_429_1h),
      userQuota429Pct: asNum(o.user_quota_429_pct),
      errors5xx1h: asNum(o.errors_5xx_1h),
      errors5xxPct: asNum(o.errors_5xx_pct),
      reqs24h: asNum(o.reqs_24h),
      tokens24h: asNum(o.tokens_24h),
      nonCachedTokens24h: asNum(o.non_cached_tokens_24h),
    };
  }

  function resolveBucketSurfaceTotals(
    b: ObsQuotaBucket,
    surfaceOrEndpoint: string,
  ): ObsAllUsersWindow | null {
    const map = b.surfaceAggregateTotals;
    if (!map) return null;
    const norm = surfaceOrEndpoint.trim().toLowerCase();
    if (!norm) return null;
    if (map[norm]) return map[norm];
    const provPrefix = b.provider ? `${b.provider.toLowerCase()}:` : '';
    const shortKey = provPrefix && norm.startsWith(provPrefix) ? norm.slice(provPrefix.length) : norm;
    if (map[shortKey]) return map[shortKey];
    const qualifiedKey = provPrefix && !norm.includes(':') ? `${provPrefix}${norm}` : norm;
    if (map[qualifiedKey]) return map[qualifiedKey];
    for (const [k, v] of Object.entries(map)) {
      const kl = k.toLowerCase();
      if (kl === norm || kl === shortKey || kl === qualifiedKey) return v;
    }
    return null;
  }

  function normalizeBucket(raw: Record<string, unknown>, nowMs: number): ObsQuotaBucket {
    const meta = (raw.meta && typeof raw.meta === 'object' ? raw.meta : {}) as Record<string, unknown>;
    const noLimit = Boolean(raw.no_limit);
    const remFrac = noLimit ? 1 : asNum(raw.remaining_fraction);
    const remPct = noLimit ? 100 : asNum(raw.remaining_pct) ?? (remFrac != null ? Math.round(remFrac * 1000) / 10 : null);
    const usedPct = noLimit ? 0 : asNum(raw.used_pct) ?? (remPct != null ? Math.round((100 - remPct) * 10) / 10 : null);
    const resetTimeMs = asNum(raw.reset_time_ms);
    const resetInMs = asNum(raw.reset_in_ms) ?? (resetTimeMs != null ? Math.max(0, resetTimeMs - nowMs) : null);
    const rawRules = meta.how_usage_affects_quota;
    const rules = Array.isArray(rawRules) ? rawRules.map((x) => asStr(x)).filter(Boolean) : typeof rawRules === 'string' ? rawRules.split('|').map((s) => s.trim()).filter(Boolean) : [];
    return {
      bucketKey: asStr(raw.bucket_key), bucketId: asStr(raw.bucket_id) || asStr(raw.bucket_key),
      displayName: asStr(raw.display_name) || asStr(raw.bucket_id) || asStr(raw.bucket_key),
      provider: asStr(raw.provider) || 'unknown', surface: asStr(raw.surface),
      sharingScope: asStr(raw.sharing_scope) || (noLimit ? 'unmetered' : 'isolated'),
      capacity: asNum(raw.capacity), capacityUnit: asStr(raw.capacity_unit), window: asStr(raw.window),
      noLimit, sheddable: Boolean(raw.sheddable ?? meta.sheddable ?? false),
      remainingFraction: remFrac, remainingPct: remPct, usedPct,
      remainingUnitsEst: asNum(raw.remaining_units_est), usedUnitsEst: asNum(raw.used_units_est),
      resetTimeMs, resetInMs, burnPctPerHr: asNum(raw.burn_pct_per_hr), deltaPct: asNum(raw.delta_pct),
      activeAgentsCount: asNum(raw.active_agents_count) ?? 0, assignedAgentsCount: asNum(raw.assigned_agents_count) ?? 0,
      rules, isFallback: false,
      aggregateReqs1h: asNum(raw.aggregate_reqs_1h ?? meta.aggregate_reqs_1h ?? (meta.aggregate as Record<string, unknown> | undefined)?.reqs_1h),
      aggregateRpm: asNum(raw.aggregate_rpm ?? meta.aggregate_rpm ?? (meta.aggregate as Record<string, unknown> | undefined)?.rpm),
      aggregateThrottlePct: asNum(raw.aggregate_throttle_pct ?? meta.aggregate_throttle_pct ?? (meta.aggregate as Record<string, unknown> | undefined)?.throttle_pct),
      aggregateCapacity429Pct: asNum(raw.aggregate_capacity_429_pct ?? meta.aggregate_capacity_429_pct ?? (meta.aggregate as Record<string, unknown> | undefined)?.capacity_429_pct),
      aggregateErrors5xxPct: asNum(raw.aggregate_errors_5xx_pct ?? meta.aggregate_errors_5xx_pct ?? (meta.aggregate as Record<string, unknown> | undefined)?.errors_5xx_pct),
      aggregateReqs24h: asNum(raw.aggregate_reqs_24h ?? meta.aggregate_reqs_24h ?? (meta.aggregate as Record<string, unknown> | undefined)?.reqs_24h),
      aggregateTokens24h: asNum(raw.aggregate_tokens_24h ?? meta.aggregate_tokens_24h ?? (meta.aggregate as Record<string, unknown> | undefined)?.tokens_24h),
      aggregateNonCachedTokens24h: asNum(raw.aggregate_non_cached_tokens_24h ?? meta.aggregate_non_cached_tokens_24h ?? (meta.aggregate as Record<string, unknown> | undefined)?.non_cached_tokens_24h),
      sharedModelCount: asNum(raw.shared_model_count ?? meta.shared_model_count),
      topModels: asStrList(raw.top_models ?? meta.top_models),
      burnWindowLabel: asStr(raw.burn_window_label) || asStr(meta.burn_window_label),
      surfaceAggregateTotals: (() => {
        const sat = (raw.surface_aggregate_totals ?? meta.surface_aggregate_totals) as Record<string, unknown> | undefined;
        if (!sat || typeof sat !== 'object') return null;
        if (asNum(sat.reqs_1h) != null || asNum(sat.rpm) != null) {
          const single = normAggregateWindow(sat);
          if (!single) return null;
          const surfKey = (asStr(raw.surface) || asStr(raw.bucket_key) || 'default').toLowerCase();
          return { [surfKey]: single };
        }
        const out: Record<string, ObsAllUsersWindow> = {};
        for (const [k, val] of Object.entries(sat)) {
          const parsed = normAggregateWindow(val);
          if (parsed) out[k.toLowerCase()] = parsed;
        }
        return Object.keys(out).length > 0 ? out : null;
      })(),
      rpmLimit: asNum(raw.rpm_limit ?? meta.rpm_limit),
      tpmLimit: asNum(raw.tpm_limit ?? meta.tpm_limit),
      mechanics: asStr(raw.mechanics ?? meta.mechanics),
      sourceLinks: normSourceLinks(raw.source_links ?? meta.source_links),
    };
  }

  interface ObsColdModelsBridge {
    inFlight: boolean;
    settled: boolean;
    ver: number;
    rawModelsOverlay: Partial<ObsStoreState> | null;
    isColdLoading: (raw?: ObsStoreState | null) => boolean;
    ensureColdFetch: () => void;
  }

  let lastNormRaw: ObsStoreState | null = null;
  let lastNormSnap: ObsNormalizedSnapshot | null = null;
  let lastNormColdVer = -1;
  let lastNormAtMs = 0;

  const coldBridge: ObsColdModelsBridge = {
    inFlight: false,
    settled: false,
    ver: 0,
    rawModelsOverlay: null,
    isColdLoading(raw?: ObsStoreState | null): boolean {
      if (coldBridge.settled) return false;
      const target = raw ?? uiState.cachedRaw ?? (I().state() as unknown as ObsStoreState | undefined);
      if (!target) return true;
      const r = target as unknown as Record<string, unknown>;
      const hasMeta =
        Boolean(asStr(r.boot_id)) ||
        asNum(r.server_now_ms) != null ||
        Boolean(asStr(r.active_store_id)) ||
        Boolean(asStr(r.store_path));
      if (hasMeta || (Array.isArray(target.models) && target.models.length > 0)) {
        coldBridge.settled = true;
        return false;
      }
      return !coldBridge.rawModelsOverlay;
    },
    ensureColdFetch(): void {
      if (coldBridge.inFlight || coldBridge.settled || coldBridge.rawModelsOverlay) return;
      const raw = uiState.cachedRaw ?? (I().state() as unknown as ObsStoreState | undefined);
      if (!coldBridge.isColdLoading(raw)) return;
      coldBridge.inFlight = true;
      void (async () => {
        try {
          const res = await I().api<Partial<ObsStoreState>>('/api/models');
          if (res.ok && res.data && Array.isArray(res.data.models) && res.data.models.length > 0) {
            coldBridge.rawModelsOverlay = res.data;
            coldBridge.ver += 1;
          } else {
            coldBridge.settled = true;
            coldBridge.ver += 1;
          }
        } catch {
          coldBridge.settled = true;
          coldBridge.ver += 1;
        } finally {
          coldBridge.inFlight = false;
          const m = uiState.lastMount;
          if (m && m.body.isConnected && renderFn) renderFn(m.body, m.pane, m.ctx);
        }
      })();
    },
  };
  (window as unknown as { __IMP_MODELS_COLD?: ObsColdModelsBridge }).__IMP_MODELS_COLD = coldBridge;

  function normalizeSnapshot(rawInput: ObsStoreState): ObsNormalizedSnapshot {
    const rawRec = rawInput as unknown as Record<string, unknown>;
    const hasLiveMeta =
      Boolean(asStr(rawRec.boot_id)) ||
      asNum(rawRec.server_now_ms) != null ||
      Boolean(asStr(rawRec.active_store_id)) ||
      Boolean(asStr(rawRec.store_path)) ||
      (Array.isArray(rawInput.models) && rawInput.models.length > 0);
    if (hasLiveMeta) {
      if (!coldBridge.settled) {
        coldBridge.settled = true;
        coldBridge.rawModelsOverlay = null;
      }
    }
    const raw: ObsStoreState =
      !hasLiveMeta && coldBridge.rawModelsOverlay
        ? {
            ...rawInput,
            models: coldBridge.rawModelsOverlay.models ?? rawInput.models,
            quota_buckets: coldBridge.rawModelsOverlay.quota_buckets ?? rawInput.quota_buckets,
            switch_plan: coldBridge.rawModelsOverlay.switch_plan ?? rawInput.switch_plan,
            usage_summary: coldBridge.rawModelsOverlay.usage_summary ?? rawInput.usage_summary,
            slot_rollups: coldBridge.rawModelsOverlay.slot_rollups ?? rawInput.slot_rollups,
            endpoint_rollups: coldBridge.rawModelsOverlay.endpoint_rollups ?? rawInput.endpoint_rollups,
            mine_usage_summary: coldBridge.rawModelsOverlay.mine_usage_summary ?? rawInput.mine_usage_summary,
            default_model: coldBridge.rawModelsOverlay.default_model ?? rawInput.default_model,
          }
        : rawInput;

    const nowWall = Date.now();
    if (
      lastNormSnap &&
      lastNormRaw === rawInput &&
      lastNormColdVer === coldBridge.ver &&
      (asNum(raw.server_now_ms) != null || nowWall - lastNormAtMs < 1000)
    ) {
      return lastNormSnap;
    }

    const stripOwnProvider = (rawId: string, prov: string): string => {
      const t = rawId.trim();
      const p = prov.trim().toLowerCase();
      if (p) {
        if (t.toLowerCase().startsWith(`${p}:`)) return t.slice(p.length + 1).trim();
        if (t.toLowerCase().startsWith(`${p}/`)) return t.slice(p.length + 1).trim();
      }
      return t;
    };
    const nowMs = asNum(raw.server_now_ms) ?? nowWall;
    const rawModels = (raw.models || []).map((m) => normalizeModel(m, nowMs)).filter((m) => m.id.length > 0);
    const buckets = (raw.quota_buckets || []).map((b) => normalizeBucket(b, nowMs)).filter((b) => b.bucketKey.length > 0);
    const envLanes = collectEnvLanes([
      ...rawModels.map((m) => m.surface),
      ...rawModels.flatMap((m) => m.surfaces),
      ...buckets.map((b) => b.surface),
    ]);
    const modelIdSet = new Set(rawModels.map((m) => `${m.provider.toLowerCase()}\0${m.id.toLowerCase()}`));
    const models = rawModels.filter((m) => {
      if (m.inConfig) return true;
      const prov = m.provider.toLowerCase();
      const withoutProv = stripOwnProvider(m.id, prov);
      const envMatch = splitEnvLanePrefix(withoutProv, envLanes);
      if (!envMatch) return true;
      const env = envMatch[0];
      const bare = envMatch[1].toLowerCase();
      // Drop redundant unconfigured env-prefixed ghost rows only when same-provider canonical row exists.
      return !(
        modelIdSet.has(`${prov}\0${bare}`) ||
        modelIdSet.has(`${prov}\0${bare}@${env}`) ||
        (prov ? modelIdSet.has(`${prov}\0${prov}:${bare}`) : false) ||
        (prov ? modelIdSet.has(`${prov}\0${prov}/${bare}`) : false)
      );
    });
    const switchPlan: ObsSwitchRec[] = (raw.switch_plan || []).map((r) => ({
      storeId: asStr(r.store_id), agentId: asStr(r.agent_id), currentModel: asStr(r.current_model),
      currentBucket: asStr(r.current_bucket), currentHeadroomPct: asNum(r.current_headroom_pct),
      reason: asStr(r.reason), severity: asStr(r.severity) || 'P1',
      recommendedModel: asStr(r.recommended_model), recommendedBucket: asStr(r.recommended_bucket),
      recommendedHeadroomPct: asNum(r.recommended_headroom_pct),
    }));
    const u = (raw.usage_summary || {}) as Record<string, unknown>;
    const tokensIn = asNum(u.tokens_in) ?? 0;
    const tokensCached = asNum(u.tokens_cached) ?? 0;
    const tokensOut = asNum(u.tokens_out) ?? 0;
    const tokensThought = asNum(u.tokens_thought) ?? 0;
    const nonCachedTokens = asNum(u.non_cached_tokens) ?? Math.max(0, tokensIn - tokensCached) + tokensOut + tokensThought;
    const usageByModel = new Map<string, ObsModelUsageRow>();
    const rawPerModel = (u.per_model && typeof u.per_model === 'object' ? u.per_model : {}) as Record<string, unknown>;
    for (const [mKey, val] of Object.entries(rawPerModel)) {
      if (!val || typeof val !== 'object') continue;
      const mv = val as Record<string, unknown>;
      const mIn = asNum(mv.tokens_in) ?? 0;
      const mCached = Math.min(mIn, asNum(mv.tokens_cached) ?? 0);
      const mOut = asNum(mv.tokens_out) ?? 0;
      const mThought = asNum(mv.tokens_thought) ?? 0;
      const mUncached = Math.max(0, mIn - mCached);
      usageByModel.set(mKey, {
        model: mKey,
        requests: asNum(mv.requests) ?? 0,
        uncachedInputTokens: mUncached,
        cachedTokens: mCached,
        thoughtTokens: mThought,
        outputTokens: mOut,
        nonCachedTokens: asNum(mv.non_cached_tokens) ?? (mUncached + mOut + mThought),
        totalTokens: asNum(mv.total_tokens) ?? (mIn + mOut + mThought),
        errors429: asNum(mv.errors_429) ?? 0,
      });
    }
    const usageByBucket = new Map<string, ObsModelUsageRow & { lastModel: string }>();
    const rawPerBucket = (u.per_bucket && typeof u.per_bucket === 'object' ? u.per_bucket : {}) as Record<string, unknown>;
    for (const [bKey, val] of Object.entries(rawPerBucket)) {
      if (!val || typeof val !== 'object') continue;
      const bv = val as Record<string, unknown>;
      const bIn = asNum(bv.tokens_in) ?? 0;
      const bCached = Math.min(bIn, asNum(bv.tokens_cached) ?? 0);
      const bOut = asNum(bv.tokens_out) ?? 0;
      const bThought = asNum(bv.tokens_thought) ?? 0;
      const bUncached = Math.max(0, bIn - bCached);
      usageByBucket.set(bKey, {
        model: bKey,
        lastModel: asStr(bv.last_model),
        requests: asNum(bv.requests) ?? 0,
        uncachedInputTokens: bUncached,
        cachedTokens: bCached,
        thoughtTokens: bThought,
        outputTokens: bOut,
        nonCachedTokens: asNum(bv.non_cached_tokens) ?? (bUncached + bOut + bThought),
        totalTokens: asNum(bv.total_tokens) ?? (bIn + bOut + bThought),
        errors429: asNum(bv.errors_429) ?? 0,
      });
    }
    const agents: ObsAgentRef[] = (raw.agents || []).map((a) => ({
      id: asStr(a.id), storeId: asStr(a.store_id),
      model: asStr(a.meta?.runtime_model) || asStr(a.spec?.model) || asStr(a.meta?.model) || asStr(a.model),
      online: Boolean(a.online), liveStatus: asStr(a.live_status) || (a.offline ? 'offline' : 'idle'), workingOn: asStr(a.working_on),
    }));
    const agentsByModel = new Map<string, string[]>();
    for (const ag of agents) {
      if (!ag.model) continue;
      const list = agentsByModel.get(ag.model) || [];
      if (!list.includes(ag.id)) list.push(ag.id);
      agentsByModel.set(ag.model, list);
    }
    const rawPerAgent = (u.per_agent && typeof u.per_agent === 'object' ? u.per_agent : {}) as Record<string, unknown>;
    for (const [agId, val] of Object.entries(rawPerAgent)) {
      if (!val || typeof val !== 'object') continue;
      const lm = asStr((val as Record<string, unknown>).last_model);
      if (!lm) continue;
      const list = agentsByModel.get(lm) || [];
      if (!list.includes(agId)) list.push(agId);
      agentsByModel.set(lm, list);
    }
    const normAgg = normAggregateWindow;
    const slotRollups: ObsCmdSlotRollup[] = (Array.isArray(raw.slot_rollups) ? raw.slot_rollups : []).map((sr) => ({
      slotId: asStr(sr.slot_id),
      label: asStr(sr.label) || asStr(sr.slot_id),
      tier: asStr(sr.tier),
      servingPath: asStr(sr.serving_path),
      variants: asStrList(sr.variants),
      mine1h: normUsageWindow(sr.mine_1h, 60),
      mine24h: normUsageWindow(sr.mine_24h, 1440),
      mineAll: normUsageWindow(sr.mine_all),
      lastUsedMs: asNum(sr.last_used_ms),
      activeAgents: asStrList(sr.active_agents),
      allUsers1h: normAgg(sr.all_users_1h),
      byEndpoint: (Array.isArray(sr.by_endpoint) ? sr.by_endpoint : []).map((er) => {
        const eo = (er && typeof er === 'object' ? er : {}) as Record<string, unknown>;
        return {
          endpoint: asStr(eo.endpoint),
          mine1h: normUsageWindow(eo.mine_1h, 60),
          mine24h: normUsageWindow(eo.mine_24h, 1440),
          mineAll: normUsageWindow(eo.mine_all),
          allUsers1h: normAgg(eo.all_users_1h),
        };
      }),
      variantBreakdown: (Array.isArray(sr.variant_breakdown) ? sr.variant_breakdown : []).map((vr) => {
        const vo = (vr && typeof vr === 'object' ? vr : {}) as Record<string, unknown>;
        return {
          model: asStr(vo.model),
          mine1h: normUsageWindow(vo.mine_1h, 60),
          mine24h: normUsageWindow(vo.mine_24h, 1440),
          allUsers1h: normAgg(vo.all_users_1h),
        };
      }),
      sourceLinks: normSourceLinks(sr.source_links),
      guardrailBounds: normGuardrailBounds(sr.guardrail_bounds),
    }));
    const endpointRollups: ObsEndpointRollup[] = (Array.isArray(raw.endpoint_rollups) ? raw.endpoint_rollups : []).map((er) => ({
      endpoint: asStr(er.endpoint),
      endpointInferred: Boolean(er.endpoint_inferred),
      endpointLabel: asStr(er.endpoint_label),
      provider: asStr(er.provider),
      servingPaths: asStrList(er.serving_paths),
      telemetryStatus: asStr(er.telemetry_status) || 'local_only',
      mine1h: normUsageWindow(er.mine_1h, 60),
      mine24h: normUsageWindow(er.mine_24h, 1440),
      mineAll: normUsageWindow(er.mine_all),
      activeAgents: asStrList(er.active_agents),
      lastUsedMs: asNum(er.last_used_ms),
      allUsers1h: normAgg(er.all_users_1h),
      surfaceTotals: normAgg(er.surface_totals),
      modelCount: asNum(er.model_count) ?? 0,
      sourceLinks: normSourceLinks(er.source_links),
    }));
    const rawMineSum = (raw.mine_usage_summary && typeof raw.mine_usage_summary === 'object' ? raw.mine_usage_summary : null) as Record<string, unknown> | null;
    const mineUsageSummary: ObsMineUsageSummary | null = rawMineSum
      ? {
          source: asStr(rawMineSum.source) || 'store',
          w1h: normUsageWindow(rawMineSum.w1h, 60),
          w24h: normUsageWindow(rawMineSum.w24h, 1440),
          wall: normUsageWindow(rawMineSum.wall),
          activeAgents: asStrList(rawMineSum.active_agents),
          sourceLinks: normSourceLinks(rawMineSum.source_links),
        }
      : null;
    const activeStoreId = asStr(raw.active_store_id);
    const rawSel = (rawRec.selected && typeof rawRec.selected === 'object' ? rawRec.selected : null) as Record<string, unknown> | null;
    const configSource = asStr(rawRec.config_source) || models.find((m) => m.configSource)?.configSource || '';
    const selectedModelId = asStr(rawSel?.model_id);
    const out: ObsNormalizedSnapshot = {
      models, buckets, switchPlan,
      usage: { requests: asNum(u.requests) ?? 0, tokensIn, tokensCached, tokensOut, tokensThought, nonCachedTokens, errors429: asNum(u.errors_429) ?? 0 },
      usageByModel, usageByBucket, agentsByModel,
      agents, slotRollups, endpointRollups, mineUsageSummary,
      defaultModel: asStr(raw.default_model) || '(none)', configSource, selectedModelId, nowMs, storeKey: `${activeStoreId}|${asStr(raw.store_path)}`, activeStoreId,
    };
    lastNormRaw = rawInput;
    lastNormSnap = out;
    lastNormColdVer = coldBridge.ver;
    lastNormAtMs = nowWall;
    return out;
  }

  const localUsageCache = new WeakMap<ObsNormalizedSnapshot, WeakMap<ObsModel, ObsLocalUsageSummary>>();

  function resolveLocalUsage(
    m: ObsModel,
    snap: ObsNormalizedSnapshot,
  ): ObsLocalUsageSummary {
    let byModel = localUsageCache.get(snap);
    const hit = byModel?.get(m);
    if (hit) return hit;
    let envLanes = envLanesCache.get(snap);
    if (!envLanes) {
      envLanes = collectEnvLanes([
        ...snap.models.map((x) => x.surface),
        ...snap.models.flatMap((x) => x.surfaces),
        ...snap.buckets.map((b) => b.surface),
      ]);
      envLanesCache.set(snap, envLanes);
    }
    const cand = new Set<string>();
    const stripProviderPrefix = (s: string): string => {
      const t = s.trim();
      if (!t) return '';
      const prov = m.provider.trim().toLowerCase();
      if (prov) {
        if (t.toLowerCase().startsWith(`${prov}:`)) return t.slice(prov.length + 1).trim();
        if (t.toLowerCase().startsWith(`${prov}/`)) return t.slice(prov.length + 1).trim();
      }
      if (t.includes(':')) return t.slice(t.lastIndexOf(':') + 1).trim();
      return t;
    };
    const hasEnvPrefix = splitEnvLanePrefix(stripProviderPrefix(m.id), envLanes) !== null;
    const stripBare = (s: string): string => {
      const afterColon = stripProviderPrefix(s);
      return afterColon.includes('/') ? afterColon.slice(afterColon.lastIndexOf('/') + 1) : afterColon;
    };
    const addKey = (k: string, allowBare = true) => {
      const t = k.trim();
      if (!t) return;
      cand.add(t);
      const provStripped = stripProviderPrefix(t);
      if (provStripped) cand.add(provStripped);
      if (allowBare && splitEnvLanePrefix(provStripped, envLanes) === null) {
        const bare = stripBare(t);
        if (bare) cand.add(bare);
      }
    };
    addKey(m.id, !hasEnvPrefix);
    if (!hasEnvPrefix) addKey(m.slug, true);
    if (m.provider) {
      addKey(`${m.provider}:${m.id}`, !hasEnvPrefix);
      if (!hasEnvPrefix && m.slug) addKey(`${m.provider}:${m.slug}`, true);
    }
    for (const s of m.surfaces) addKey(`${s}:${m.id}`, !hasEnvPrefix);
    if (!hasEnvPrefix) {
      for (const a of m.aliases) {
        addKey(a, true);
        if (m.provider) addKey(`${m.provider}:${a}`, true);
      }
    }
    const matchKey = (k: string): boolean => {
      if (cand.has(k)) return true;
      const idx = k.indexOf(':');
      if (idx <= 0) return false;
      const prefix = k.slice(0, idx);
      const bare = k.slice(idx + 1);
      const prefixOk = !prefix || prefix === m.provider || m.surfaces.includes(prefix);
      if (!prefixOk) return false;
      return cand.has(bare) || (!hasEnvPrefix && cand.has(stripBare(bare)));
    };
    let requests = 0;
    let totalTokens = 0;
    let uncachedInputTokens = 0;
    let cachedTokens = 0;
    let thoughtTokens = 0;
    let outputTokens = 0;
    let nonCachedTokens = 0;
    let errors429 = 0;
    let errors429Tracked = true;
    let estWeightedUnits: number | null = null;
    let weightedUnitLabel: string | null = null;
    let matchedByBucket = false;
    if (m.bucketKey && snap.usageByBucket?.has(m.bucketKey)) {
      const brow = snap.usageByBucket.get(m.bucketKey)!;
      const lmBare = brow.lastModel ? stripBare(brow.lastModel) : '';
      const idBare = stripBare(m.id);
      if (brow.requests > 0 && (!lmBare || cand.has(lmBare) || cand.has(brow.lastModel) || (idBare && lmBare === idBare))) {
        requests = brow.requests;
        totalTokens = brow.totalTokens;
        uncachedInputTokens = brow.uncachedInputTokens;
        cachedTokens = brow.cachedTokens;
        thoughtTokens = brow.thoughtTokens;
        outputTokens = brow.outputTokens;
        nonCachedTokens = brow.nonCachedTokens;
        errors429 = brow.errors429;
        matchedByBucket = true;
      }
    }
    const seenUsageKeys = new Set<string>();
    if (!matchedByBucket) {
      for (const [k, row] of snap.usageByModel) {
        if (!matchKey(k) || seenUsageKeys.has(k)) continue;
        seenUsageKeys.add(k);
        requests += row.requests;
        totalTokens += row.totalTokens;
        uncachedInputTokens += row.uncachedInputTokens;
        cachedTokens += row.cachedTokens;
        thoughtTokens += row.thoughtTokens;
        outputTokens += row.outputTokens;
        nonCachedTokens += row.nonCachedTokens;
        errors429 += row.errors429;
      }
    }
    const agentSet = new Set<string>();
    for (const [k, ags] of snap.agentsByModel) {
      if (!matchKey(k)) continue;
      for (const a of ags) agentSet.add(a);
    }
    if (m.myUsage) {
      const w = m.myUsage.w24h;
      if (w.errors429Tracked === false || m.myUsage.w1h.errors429Tracked === false) {
        errors429Tracked = false;
      }
      if (w.estWeightedUnits != null) estWeightedUnits = w.estWeightedUnits;
      if (w.weightedUnitLabel) weightedUnitLabel = w.weightedUnitLabel;
      if (w.requests > requests) {
        requests = w.requests;
        totalTokens = w.totalTokens;
        cachedTokens = w.tokensCached;
        uncachedInputTokens = Math.max(0, w.tokensIn - w.tokensCached);
        thoughtTokens = w.tokensThought;
        outputTokens = w.tokensOut;
        nonCachedTokens = w.nonCachedTokens;
        errors429 = w.errors429;
      }
      for (const a of m.myUsage.activeAgents) agentSet.add(a);
    }
    const summary: ObsLocalUsageSummary = {
      requests,
      totalTokens,
      uncachedInputTokens,
      cachedTokens,
      thoughtTokens,
      outputTokens,
      nonCachedTokens: nonCachedTokens || (uncachedInputTokens + thoughtTokens + outputTokens),
      errors429,
      errors429Tracked,
      estWeightedUnits,
      weightedUnitLabel,
      agents: Array.from(agentSet),
    };
    if (!byModel) {
      byModel = new WeakMap();
      localUsageCache.set(snap, byModel);
    }
    byModel.set(m, summary);
    return summary;
  }

  function fmtRpm(n: number | null | undefined): string {
    if (n == null || !Number.isFinite(n)) return '—';
    if (n >= 10) return fmtCompact(Math.round(n));
    if (n === 0) return '0';
    return n.toFixed(2).replace(/\.?0+$/, '');
  }

  function deriveGuardrail24hTotals(
    gb: ObsGuardrailBounds | null | undefined,
  ): { reqs24h: number; tokens24h: number; nonCachedTokens24h: number | null } | null {
    if (!gb || gb.endpointSource === 'unavailable') return null;
    if (!gb.series24h.length) {
      return gb.totals24h ?? null;
    }
    const ws = Math.max(1, gb.windowSeconds || 300);
    let reqs24 = 0;
    let tok24 = 0;
    let uncachedTok24 = 0;
    let hasUncached = false;
    for (const pt of gb.series24h) {
      reqs24 += pt.endpointQps * ws;
      tok24 += (pt.endpointInputTps + pt.endpointOutputTps) * ws;
      if (pt.endpointUncachedInputTps != null) {
        hasUncached = true;
        uncachedTok24 += (pt.endpointUncachedInputTps + pt.endpointOutputTps) * ws;
      }
    }
    return {
      reqs24h: Math.round(reqs24),
      tokens24h: Math.round(tok24),
      nonCachedTokens24h: hasUncached ? Math.round(uncachedTok24) : null,
    };
  }

  function resolveMineVsAllInput(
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
  ): ObsMineVsAllInput {
    const loc = resolveLocalUsage(m, snap);
    const emptyWin = (
      reqs: number,
      err429: number,
      tok: number,
      tracked = true,
      weightedUnits: number | null = null,
      unitLabel: string | null = null,
    ): ObsUsageWindowCounts => ({
      requests: reqs,
      errors429: err429,
      errors429Tracked: tracked,
      estWeightedUnits: weightedUnits,
      weightedUnitLabel: unitLabel,
      rpm: null,
      throttlePct: reqs > 0 ? Math.round((err429 / reqs) * 10000) / 100 : 0,
      tokensIn: 0,
      tokensCached: 0,
      tokensOut: 0,
      tokensThought: 0,
      nonCachedTokens: tok,
      totalTokens: tok,
    });
    const mine1h = opts?.mine1h ?? m.myUsage?.w1h ?? emptyWin(0, 0, 0, loc.errors429Tracked, null, loc.weightedUnitLabel ?? null);
    const mine24h = opts?.mine24h ?? m.myUsage?.w24h ?? emptyWin(loc.requests, loc.errors429, loc.totalTokens, loc.errors429Tracked, loc.estWeightedUnits, loc.weightedUnitLabel ?? null);
    const mineAll = opts?.mineAll ?? m.myUsage?.wall ?? emptyWin(loc.requests, loc.errors429, loc.totalTokens, loc.errors429Tracked, loc.estWeightedUnits, loc.weightedUnitLabel ?? null);
    const err5xxPct = effectiveDisjoint5xxPct(m);
    const gbFallback = deriveGuardrail24hTotals(
      (m.guardrailBounds && (m.guardrailBounds.series24h.length > 0 || m.guardrailBounds.totals24h != null)
        ? m.guardrailBounds
        : null)
        ?? (m.slotFamily ? snap.slotRollups.find((sr) => sr.slotId === m.slotFamily)?.guardrailBounds : null),
    );
    const hasPerModelAll = !m.aggregatePoolLevel && (
      m.aggregateRpm != null
      || m.aggregateReqs1h != null
      || m.aggregateReqs24h != null
      || m.aggregateTokens24h != null
      || gbFallback != null
    );
    const allUsers1h: ObsAllUsersWindow | null = hasPerModelAll
      ? {
          reqs1h: m.aggregateReqs1h ?? 0,
          rpm: m.aggregateRpm ?? ((m.aggregateReqs1h ?? 0) / 60),
          throttled1h: m.aggregateThrottled1h ?? 0,
          errors1h: m.aggregateErrors5xx1h ?? 0,
          throttlePct: m.aggregateThrottlePct ?? 0,
          errorPct: err5xxPct,
          capacity429_1h: m.aggregateCapacity429_1h,
          capacity429Pct: effectiveCapacity429Pct(m),
          userQuota429_1h: m.aggregateUserQuota429_1h,
          userQuota429Pct: m.aggregateUserQuota429Pct,
          errors5xx1h: m.aggregateErrors5xx1h,
          errors5xxPct: err5xxPct,
          reqs24h: m.aggregateReqs24h ?? gbFallback?.reqs24h ?? null,
          tokens24h: m.aggregateTokens24h ?? gbFallback?.tokens24h ?? null,
          nonCachedTokens24h: m.aggregateNonCachedTokens24h ?? gbFallback?.nonCachedTokens24h ?? null,
        }
      : null;
    let scopeNote = opts?.scopeNote;
    if (!scopeNote && (m.aggregatePoolLevel || (!hasPerModelAll && (bMatch?.aggregateRpm != null || bMatch?.aggregateReqs1h != null)))) {
      const poolReqs = m.aggregatePoolLevel ? (m.aggregateReqs1h ?? 0) : (bMatch?.aggregateReqs1h ?? 0);
      const poolRpm = m.aggregatePoolLevel ? (m.aggregateRpm ?? (poolReqs / 60)) : (bMatch?.aggregateRpm ?? (poolReqs / 60));
      scopeNote = `No per-model remote telemetry · shared pool ${formatUsageLine({ scope: 'All', window: '1h', requests: poolReqs, rpm: poolRpm })}.`;
    }
    return {
      mine1h,
      mine24h,
      mineAll,
      allUsers1h,
      scopeNote,
      compact: opts?.compact,
    };
  }

  function formatUsageLabel(spec: Pick<ObsUsageLineSpec, 'scope' | 'window'>): string {
    return `${spec.scope} ${spec.window}`;
  }

  function formatUsageValue(spec: ObsUsageLineSpec): string {
    if (spec.unavailableText) return spec.unavailableText;
    const reqs = Math.max(0, spec.requests ?? 0);
    const parts: string[] = [];
    if (spec.window === '1h') {
      const rpm = spec.rpm != null ? spec.rpm : (reqs / 60);
      parts.push(`${fmtCompact(reqs)} reqs (${fmtRpm(rpm)}/m)`);
    } else {
      parts.push(`${fmtCompact(reqs)} reqs`);
    }
    if (spec.totalTokens != null && spec.totalTokens > 0) {
      parts.push(`${fmtCompact(spec.totalTokens)} tok`);
    }
    if (spec.estWeightedUnits != null && spec.estWeightedUnits > 0) {
      parts.push(`~${fmtCompact(spec.estWeightedUnits)} ${spec.weightedUnitLabel || 'units'}`);
    }
    if (spec.cap429Pct != null && spec.cap429Pct >= 0.5) {
      parts.push(`${spec.cap429Pct.toFixed(0)}% cap-429`);
    }
    if (spec.user429Pct != null && spec.user429Pct >= 0.5) {
      parts.push(`${spec.user429Pct.toFixed(0)}% quota-429`);
    }
    return parts.join(' · ');
  }

  function formatUsageLine(spec: ObsUsageLineSpec): string {
    return `${formatUsageLabel(spec)} ${formatUsageValue(spec)}`;
  }

  function formatUsageSubtotal(spec: ObsUsageSubtotalSpec): string {
    const parts = [
      `Mine 1h ${fmtCompact(spec.mine1hReqs)} reqs`,
      `Mine 24h ${fmtCompact(spec.mine24hReqs)} reqs`,
    ];
    if (spec.mine24hTok != null && spec.mine24hTok > 0) {
      parts.push(`${fmtCompact(spec.mine24hTok)} tok`);
    }
    if (spec.all1hReqs != null) {
      parts.push(`All 1h ${fmtCompact(spec.all1hReqs)} reqs`);
    }
    return parts.join(' · ');
  }

  function buildMineVsAllTable(input: ObsMineVsAllInput): HTMLElement {
    const { mine1h, mine24h, mineAll, allUsers1h, scopeNote, compact } = input;
    const m1Rpm = mine1h.rpm != null ? mine1h.rpm : (mine1h.requests / 60);
    const mine429Tracked = mine1h.errors429Tracked !== false;
    const m1Shed = mine1h.throttlePct != null
      ? mine1h.throttlePct
      : (mine1h.requests > 0 ? (mine1h.errors429 / mine1h.requests) * 100 : 0);
    const m1ShedTxt = mine429Tracked
      ? `${m1Shed.toFixed(2)}%${mine1h.errors429 > 0 ? ` (${fmtCompact(mine1h.errors429)})` : ''}`
      : '—';
    const allCap429 = allUsers1h ? (allUsers1h.capacity429Pct ?? allUsers1h.throttlePct) : null;
    const allCapCount = allUsers1h ? (allUsers1h.capacity429_1h ?? allUsers1h.throttled1h) : 0;
    const allShedTxt = allUsers1h && allCap429 != null
      ? `${allCap429.toFixed(2)}%${allCapCount > 0 ? ` (${fmtCompact(allCapCount)})` : ''}`
      : '—';
    const all5xxPct = allUsers1h ? (allUsers1h.errors5xxPct ?? 0) : null;
    const all5xxCount = allUsers1h ? (allUsers1h.errors5xx1h ?? allUsers1h.errors1h ?? 0) : 0;
    const all5xxTxt = allUsers1h && all5xxPct != null
      ? `${all5xxPct.toFixed(2)}%${all5xxCount > 0 ? ` (${fmtCompact(all5xxCount)})` : ''}`
      : '—';
    const remoteWindowNote = 'Remote telemetry retains 1h and 24h rolling windows; unbounded all-time totals are not stored.';
    const remote24hMissingNote = '24h remote telemetry unavailable or offline for this surface.';
    const tokMineTxt = mine24h.nonCachedTokens > 0 && mine24h.nonCachedTokens !== mine24h.totalTokens
      ? `${fmtCompact(mine24h.totalTokens)} (${fmtCompact(mine24h.nonCachedTokens)} uncached)`
      : fmtCompact(mine24h.totalTokens);
    const allReqs24h = allUsers1h?.reqs24h ?? null;
    const allTok24h = allUsers1h?.tokens24h ?? null;
    const allNonCachedTok24h = allUsers1h?.nonCachedTokens24h ?? null;
    const tokAllTxt = allTok24h != null
      ? (allNonCachedTok24h != null && allNonCachedTok24h > 0 && allNonCachedTok24h !== allTok24h
        ? `${fmtCompact(allTok24h)} (${fmtCompact(allNonCachedTok24h)} uncached)`
        : fmtCompact(allTok24h))
      : '—';
    const rows: Array<{ key: string; label: string; mine: string; all: string; allTitle?: string; allMuted?: boolean; allBad?: boolean }> = [
      { key: 'reqs_1h', label: 'Reqs (1h)', mine: fmtCompact(mine1h.requests), all: allUsers1h ? fmtCompact(allUsers1h.reqs1h) : '—', allMuted: !allUsers1h },
      { key: 'rpm_1h', label: 'RPM (1h)', mine: fmtRpm(m1Rpm), all: allUsers1h ? fmtRpm(allUsers1h.rpm) : '—', allMuted: !allUsers1h },
      { key: 'shed_1h', label: 'Capacity 429 % (1h)', mine: m1ShedTxt, all: allShedTxt, allMuted: !allUsers1h },
      ...(allUsers1h?.userQuota429Pct != null && allUsers1h.userQuota429Pct > 0
        ? [{
            key: 'user_429_1h',
            label: 'User-Quota 429 % (1h)',
            mine: '—',
            all: `${allUsers1h.userQuota429Pct.toFixed(2)}%${(allUsers1h.userQuota429_1h ?? 0) > 0 ? ` (${fmtCompact(allUsers1h.userQuota429_1h)})` : ''}`,
          }]
        : []),
      {
        key: 'errors_5xx_1h',
        label: '5xx Errors % (1h)',
        mine: '—',
        all: all5xxTxt,
        allMuted: !allUsers1h,
        allBad: Boolean(all5xxPct != null && all5xxPct >= 1.0),
      },
      {
        key: 'reqs_24h',
        label: 'Reqs (24h)',
        mine: fmtCompact(mine24h.requests),
        all: allReqs24h != null ? fmtCompact(allReqs24h) : '—',
        allTitle: allReqs24h != null ? undefined : remote24hMissingNote,
        allMuted: allReqs24h == null,
      },
      { key: 'reqs_all', label: 'Reqs (All)', mine: fmtCompact(mineAll.requests), all: '—', allTitle: remoteWindowNote, allMuted: true },
      {
        key: 'tok_24h',
        label: 'Tokens (24h)',
        mine: tokMineTxt,
        all: tokAllTxt,
        allTitle: allTok24h != null ? undefined : remote24hMissingNote,
        allMuted: allTok24h == null,
      },
      ...(mine24h.estWeightedUnits != null && mine24h.estWeightedUnits > 0
        ? [{
            key: 'weighted_units_24h',
            label: `Est. ${mine24h.weightedUnitLabel || mine1h.weightedUnitLabel || 'units'} (24h)`,
            mine: fmtCompact(mine24h.estWeightedUnits),
            all: '—',
            allMuted: true,
          }]
        : []),
    ];

    const wrap = I().el('div', { class: `mobs-cmp-wrap${compact ? ' is-compact' : ''}`, 'data-mine-all-table': '1' });
    const tbl = document.createElement('table');
    tbl.className = 'mobs-cmp-tbl imp-num';
    const thead = document.createElement('thead');
    const htr = document.createElement('tr');
    htr.append(
      I().el('th', { scope: 'col' }, 'Metric'),
      I().el('th', { scope: 'col', class: 'num mobs-cmp-mine' }, 'Mine'),
      I().el('th', { scope: 'col', class: 'num mobs-cmp-all' }, 'All Users'),
    );
    thead.appendChild(htr);
    const tbody = document.createElement('tbody');
    for (const r of rows) {
      const tr = document.createElement('tr');
      tr.setAttribute('data-compare-row', r.key);
      const tdMetric = I().el('td', { class: 'mobs-cmp-metric' }, r.label);
      const tdMine = I().el('td', { class: 'num mobs-cmp-mine' }, r.mine);
      const allAttrs: Record<string, string> = { class: `num mobs-cmp-all${r.allBad ? ' mobs-bad' : r.allMuted ? ' mobs-muted' : ''}` };
      if (r.allTitle) allAttrs.title = r.allTitle;
      const tdAll = I().el('td', allAttrs, r.all);
      tr.append(tdMetric, tdMine, tdAll);
      tbody.appendChild(tr);
    }
    tbl.append(thead, tbody);
    wrap.appendChild(tbl);
    if (scopeNote) {
      wrap.appendChild(I().el('div', { class: 'mobs-muted mobs-cmp-note' }, scopeNote));
    }
    return wrap;
  }

  let selectedModelIdLocal = '';

  function resolveQuotaRegime(m: ObsModel | undefined, b?: ObsQuotaBucket): ObsQuotaRegime {
    return resolveQuotaRegimeCore(m, b);
  }

  function findTmuxWindowByPattern(pattern: RegExp, ctx?: TmuxWidgetContext): TmuxWindowRef | null {
    const rawState =
      typeof window.IMP_TMUX_STATE === 'function'
        ? window.IMP_TMUX_STATE()
        : window.IMP_TMUX_STATE;
    const stateObj = ((rawState as { state?: unknown } | null)?.state ?? rawState) as
      | { active_session?: string; sessions?: TmuxSessionRef[] }
      | undefined;
    const sessions = ctx?.sess ? [ctx.sess] : stateObj?.sessions || [];
    for (const s of sessions) {
      for (const w of s.windows || []) {
        if (w.name && pattern.test(w.name.trim())) return w;
      }
    }
    return null;
  }

  async function openUsageQuota(
    opts?: ObsUsageQuotaDeepLinkOpts,
    ctx?: TmuxWidgetContext,
  ): Promise<void> {
    try {
      const url = new URL(window.location.href);
      const sp = url.searchParams;
      sp.set('window', 'Usage');
      for (const key of ['mode', 'slot', 'pool', 'model', 'agent', 'q', 'focus', 'pane']) {
        sp.delete(key);
      }
      if (opts?.mode) sp.set('mode', opts.mode);
      if (opts?.slot) sp.set('slot', opts.slot);
      if (opts?.pool) sp.set('pool', opts.pool);
      if (opts?.model) sp.set('model', opts.model);
      if (opts?.agent) sp.set('agent', opts.agent);
      if (opts?.q) sp.set('q', opts.q);
      const curHist = window.history.state;
      const nextState =
        curHist && typeof curHist === 'object'
          ? { ...(curHist as Record<string, unknown>), __impDeepLink: true }
          : { __impDeepLink: true };
      window.history.replaceState(curHist, '', `${url.pathname}?${sp.toString()}${url.hash}`);
      window.dispatchEvent(new PopStateEvent('popstate', { state: nextState }));
      window.dispatchEvent(new CustomEvent('imp:usage-quota-navigate'));
    } catch {
      // Ignore history restrictions in non-browser harnesses.
    }
    const win = findTmuxWindowByPattern(/^usage(?:\s*&\s*quota)?$/i, ctx);
    if (win && typeof window.TMUX_RUN_CMD === 'function') {
      await window.TMUX_RUN_CMD({ cmd: 'select-window', target: win.id });
      return;
    }
    const r = await I().api<Record<string, unknown>>('/api/windows/activate', {
      body: { id: 'preset:usage' },
      skipStateRefresh: true,
    });
    if (r.ok && r.data && typeof window.TMUX_APPLY_SNAPSHOT === 'function') {
      window.TMUX_APPLY_SNAPSHOT(r.data, true);
    }
  }

  async function openModelAgents(modelId?: string, ctx?: TmuxWidgetContext): Promise<void> {
    const id = asStr(modelId).trim();
    if (id) {
      selectedModelIdLocal = id;
      if (ctx?.emit) {
        Promise.resolve(ctx.emit('pane.select', {
          window: ctx.win?.id,
          pane: uiState.lastMount?.pane?.id,
          model_id: id,
        })).catch(() => {});
      } else {
        Promise.resolve(I().api('/tmux/api/event', {
          body: { kind: 'pane.select', payload: { model_id: id } },
          skipStateRefresh: true,
        })).catch(() => {});
      }
    }
    const winRef = ctx?.win || uiState.lastMount?.ctx?.win;
    const findAgentsPane = (node: TmuxSplitNode | undefined): TmuxPaneNode | null => {
      if (!node) return null;
      if (node.node === 'pane') return node.kind === 'model-agents' ? node : null;
      return findAgentsPane(node.a) || findAgentsPane(node.b);
    };
    const existing = findAgentsPane(winRef?.root as TmuxSplitNode | undefined);
    if (existing) {
      await I().runCmd({ cmd: 'select-pane', target: existing.id });
      return;
    }
    await I().popup('model-agents', id ? `Switch Agents -> ${id}` : 'Agents & Model Switch', id ? { model_id: id } : {});
  }

  function expandAndScrollModel(modelId: string): void {
    const id = asStr(modelId).trim();
    if (!id) return;
    selectedModelIdLocal = id;
    uiState.activeView = 'models';
    uiState.rowOpen.add(id);
    const snap = uiState.cachedRaw ? normalizeSnapshot(uiState.cachedRaw) : null;
    if (snap) {
      const m = snap.models.find((x) => x.id === id || x.slug === id);
      if (m) {
        uiState.rowOpen.add(m.id);
        if (m.bucketKey) setBucketOpen(m.bucketKey, true, { persist: false, bumpRev: false });
      }
    }
    const mMount = uiState.lastMount;
    if (mMount && mMount.body.isConnected && renderFn) renderFn(mMount.body, mMount.pane, mMount.ctx);
    window.requestAnimationFrame(() => {
      const row = document.querySelector<HTMLElement>(
        `.mobs-model-row[data-rkey="m:${CSS.escape(id)}"], .mobs-model-row[data-rkey^="m:${CSS.escape(id)}@"]`,
      );
      row?.scrollIntoView({ behavior: 'smooth', block: 'nearest' });
    });
  }

  function resolveSelectedModelId(snap: ObsNormalizedSnapshot): string {
    return selectedModelIdLocal || snap.selectedModelId || '';
  }

  const g = window as unknown as { __IMP_MODELS_DATA?: ObsModelsDataApi };
  g.__IMP_MODELS_DATA = {
    uiState, DEFAULT_GROUP_BY, DEFAULT_SORT, GROUP_BY_META, SORT_KEY_META, asStr, asNum, fmtCompact, fmtPct,
    fmtDurationMs, fmtResetPt, fmtResetText, fmtAgeMs, statusTone,
    isUnavailableStatus, describeUnavailableStatus,
    isIssueStatus, isLowOrIssueModel, isFiniteLowQuotaModel, effectiveDisjoint5xxPct, effectiveCapacity429Pct, resolveSelectedModelId, resolveBucketSurfaceTotals,
    barColor, readModelsUrlParams, syncModelsUrlParams, resetModelFilters,
    hydrateBucketOpen, setBucketOpen, setManyBucketsOpen,
    setRowOpen, setManyRowsOpen,
    hydrateStarredModels, toggleStarModel, isStarredModel,
    toggleSortKey, resetSortOrder,
    resolveBucketForModel: () => undefined,
    resolveModelForBucket: (m) => m,
    resolveLocalUsage,
    resolveMineVsAllInput,
    fmtRpm,
    formatUsageLabel,
    formatUsageValue,
    formatUsageLine,
    formatUsageSubtotal,
    buildMineVsAllTable,
    deriveGuardrail24hTotals,
    resolveQuotaRegime,
    openUsageQuota,
    openModelAgents,
    expandAndScrollModel,
    effectiveProvider,
    normalizeSnapshot,
    groupAndFilterSections: () => [],
    rerenderCurrent: () => {
      const m = uiState.lastMount;
      if (m && m.body.isConnected && renderFn) renderFn(m.body, m.pane, m.ctx);
    },
    setRenderFn: (fn) => { renderFn = fn; },
  };

}
