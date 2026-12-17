import {evaluateFilterAst, parseFilterQuery} from '@imp/components';
import type {
  ObsFlatRowEntry,
  ObsGroupDim,
  ObsModel,
  ObsModelGroup,
  ObsModelsDataApi,
  ObsNormalizedSnapshot,
  ObsProbeItem,
  ObsQuotaBucket,
  ObsQuotaRegime,
  ObsSortSpec,
  ObsStoreState,
} from './obs_types';

/** Registers the Models & Quota Observatory query parser and flat-row filter. */
export function initObsQuery(): void {
  const g = window as unknown as { __IMP_MODELS_DATA?: ObsModelsDataApi };
  const D = g.__IMP_MODELS_DATA!;
  const NUMERIC_COLLATOR =
    typeof Intl !== 'undefined' && typeof Intl.Collator === 'function'
      ? new Intl.Collator(undefined, { numeric: true, sensitivity: 'base' })
      : null;

  function cmpNumeric(a: string, b: string): number {
    return NUMERIC_COLLATOR ? NUMERIC_COLLATOR.compare(a, b) : a.localeCompare(b);
  }

  function findProbeForSurface(
    probes: ObsProbeItem[],
    surface: string,
    bucketKey: string,
  ): ObsProbeItem | undefined {
    const surf = surface.trim().toLowerCase();
    const bk = bucketKey.trim().toLowerCase();
    const tail = surf.includes(':') ? (surf.split(':').pop() || '').trim() : surf;
    return probes.find((p) => {
      const t = p.target.trim().toLowerCase();
      if (!t) return false;
      return t === surf || t === bk || (Boolean(tail) && (t === tail || t.startsWith(`${surf}/`)));
    });
  }

  function resolveModelForBucket(
    m: ObsModel,
    b: ObsQuotaBucket | undefined,
    nowMs: number,
  ): ObsModel {
    if (!b || b.isFallback) return m;
    const probe = findProbeForSurface(m.probes, b.surface, b.bucketKey);
    const nextSurface = b.surface || m.surface;
    let probeStatus = probe?.status || m.status;
    const baseLower = probeStatus.toLowerCase();
    if (!b.noLimit && b.remainingPct != null && ['live', 'healthy', 'ok', 'low', 'unknown'].includes(baseLower)) {
      if (b.remainingPct <= 0) probeStatus = 'exhausted';
      else if (b.remainingPct <= 15) probeStatus = 'low';
      else if (baseLower === 'low') probeStatus = 'live';
    }
    if (!probe) {
      const availNoProbe = !D.isUnavailableStatus(probeStatus);
      return {
        ...m,
        surface: nextSurface,
        bucketKey: b.bucketKey,
        bucketId: b.bucketId,
        status: probeStatus,
        available: availNoProbe && (probeStatus.toLowerCase() === 'low' ? true : m.available),
      };
    }
    const lowStatus = probeStatus.toLowerCase();
    const isLive = lowStatus === 'live' || lowStatus === 'healthy' || lowStatus === 'ok' || lowStatus === 'low';
    const cooldownUntil = isLive ? null : m.cooldownUntil;
    if (
      !isLive &&
      cooldownUntil != null &&
      cooldownUntil > nowMs &&
      !['dead', 'non_agent', 'excluded', 'deprecated', 'unsupported'].includes(lowStatus)
    ) {
      probeStatus = '429_exhausted';
    }
    const probeAvail = !D.isUnavailableStatus(probeStatus);
    const sameStatus = probeStatus.toLowerCase() === m.status.toLowerCase();
    const probeDetail = sameStatus ? (m.probeDetail || probe.detail) : probe.detail;
    return {
      ...m,
      surface: nextSurface,
      bucketKey: b.bucketKey,
      bucketId: b.bucketId,
      status: probeStatus,
      available: probeAvail,
      cooldownUntil,
      lastError: isLive ? '' : m.lastError,
      latencyMs: probe.latencyMs ?? m.latencyMs,
      probeDetail,
    };
  }

  function modelStatusRank(m: ObsModel, nowMs: number): number {
    if (m.blocked || !m.available || D.isUnavailableStatus(m.status)) return 0;
    const s = m.status.toLowerCase();
    if (s === '429_exhausted' || s === '429' || s === 'transient' || (m.cooldownUntil != null && m.cooldownUntil > nowMs)) return 2;
    if (s === 'live') return 4;
    if (s === 'low') return 3;
    if (s === 'unknown') return 1;
    return 0;
  }

  function resolveBucketForModel(
    m: ObsModel,
    bucketByKey: Map<string, ObsQuotaBucket>,
    bucketById: Map<string, ObsQuotaBucket>,
  ): ObsQuotaBucket | undefined {
    const candidates = [
      m.bucketKey,
      m.surface && m.bucketId ? `${m.surface}:${m.bucketId}` : '',
      m.provider && m.surface && m.bucketId ? `${m.provider}:${m.surface}:${m.bucketId}` : '',
      m.bucketId,
      m.provider && m.bucketId ? `${m.provider}:${m.bucketId}` : '',
    ];
    for (const k of candidates) {
      const hit = k ? bucketByKey.get(k) : undefined;
      if (hit) return hit;
    }
    return m.bucketId ? bucketById.get(m.bucketId) : undefined;
  }

  function baseProviderName(raw: string): string {
    const t = raw.trim();
    const colon = t.indexOf(':');
    return colon > 0 ? t.slice(0, colon) : t;
  }

  function providerRank(prov: string): number {
    const p = prov.toLowerCase();
    const colon = p.indexOf(':');
    if (colon < 0) return 0;
    const lane = p.slice(colon + 1);
    const parts = lane.split('+').map((s) => s.trim()).filter(Boolean);
    if (parts.includes('prod') || parts.includes('production')) return 0;
    if (lane === 'daily' || lane === 'staging' || lane === 'stage' || lane === 'preprod') return 1;
    return 2;
  }

  function compareUsageTier(
    a: ObsModel,
    b: ObsModel,
    _ba: ObsQuotaBucket | undefined,
    _bb: ObsQuotaBucket | undefined,
    snap?: ObsNormalizedSnapshot,
  ): number {
    const m1a = a.myUsage?.w1h.requests ?? 0;
    const m1b = b.myUsage?.w1h.requests ?? 0;
    if (m1a !== m1b) return m1a - m1b;
    const m24a = snap ? D.resolveLocalUsage(a, snap).requests : (a.myUsage?.w24h.requests ?? 0);
    const m24b = snap ? D.resolveLocalUsage(b, snap).requests : (b.myUsage?.w24h.requests ?? 0);
    if (m24a !== m24b) return m24a - m24b;
    const a1a = !a.aggregatePoolLevel && a.aggregateReqs1h != null ? a.aggregateReqs1h : -1;
    const a1b = !b.aggregatePoolLevel && b.aggregateReqs1h != null ? b.aggregateReqs1h : -1;
    if (a1a !== a1b) return a1a - a1b;
    const r1a = !a.aggregatePoolLevel && a.aggregateRpm != null ? a.aggregateRpm : -1;
    const r1b = !b.aggregatePoolLevel && b.aggregateRpm != null ? b.aggregateRpm : -1;
    return r1a - r1b;
  }

  function compareModelsMulti(
    a: ObsModel,
    b: ObsModel,
    bucketByKey: Map<string, ObsQuotaBucket>,
    bucketById: Map<string, ObsQuotaBucket>,
    sortSpecs: ObsSortSpec[],
    nowMs: number,
    baOverride?: ObsQuotaBucket,
    bbOverride?: ObsQuotaBucket,
    snap?: ObsNormalizedSnapshot,
  ): number {
    const sa = D.uiState.starredModels.has(a.id) ? 1 : 0;
    const sb = D.uiState.starredModels.has(b.id) ? 1 : 0;
    if (sa !== sb) return sb - sa;

    const ba = baOverride || resolveBucketForModel(a, bucketByKey, bucketById);
    const bb = bbOverride || resolveBucketForModel(b, bucketByKey, bucketById);
    const specs = sortSpecs.length ? sortSpecs : D.DEFAULT_SORT;

    for (const s of specs) {
      const mul = s.dir === 'asc' ? 1 : -1;
      let cmp = 0;
      if (s.key === 'size') {
        const va = a.maxTokens ?? a.maxOutputTokens ?? 0;
        const vb = b.maxTokens ?? b.maxOutputTokens ?? 0;
        cmp = va - vb;
      } else if (s.key === 'quota') {
        const unavailA = a.blocked || !a.available || D.isUnavailableStatus(a.status);
        const unavailB = b.blocked || !b.available || D.isUnavailableStatus(b.status);
        const va = unavailA ? -2 : (a.noLimit || ba?.noLimit ? 100.1 : (ba?.remainingPct ?? a.quotaPct ?? -1));
        const vb = unavailB ? -2 : (b.noLimit || bb?.noLimit ? 100.1 : (bb?.remainingPct ?? b.quotaPct ?? -1));
        cmp = va - vb;
      } else if (s.key === 'reset') {
        const va = a.noLimit || ba?.noLimit ? null : (ba?.resetInMs ?? null);
        const vb = b.noLimit || bb?.noLimit ? null : (bb?.resetInMs ?? null);
        if (va == null || vb == null) {
          if (va !== vb) return va == null ? 1 : -1;
          cmp = 0;
        } else {
          cmp = va - vb;
        }
      } else if (s.key === 'burn') {
        cmp = (ba?.burnPctPerHr ?? -1) - (bb?.burnPctPerHr ?? -1);
      } else if (s.key === 'usage') {
        cmp = compareUsageTier(a, b, ba, bb, snap);
      } else if (s.key === 'agents') {
        const aa = snap ? (snap.agentsByModel.get(a.id)?.length ?? 0) : (a.myUsage?.activeAgents.length ?? 0);
        const ab = snap ? (snap.agentsByModel.get(b.id)?.length ?? 0) : (b.myUsage?.activeAgents.length ?? 0);
        cmp = aa - ab;
      } else if (s.key === 'status') {
        cmp = modelStatusRank(a, nowMs) - modelStatusRank(b, nowMs);
      } else if (s.key === 'name') {
        cmp = cmpNumeric(a.id, b.id);
        if (cmp === 0) cmp = a.id.localeCompare(b.id);
        if (cmp === 0) cmp = D.effectiveProvider(a, ba).localeCompare(D.effectiveProvider(b, bb));
      }
      if (cmp !== 0) return cmp * mul;
    }
    const idCmp = cmpNumeric(a.id, b.id);
    if (idCmp !== 0) return idCmp;
    const exactIdCmp = a.id.localeCompare(b.id);
    if (exactIdCmp !== 0) return exactIdCmp;
    const pa = D.effectiveProvider(a, ba);
    const pb = D.effectiveProvider(b, bb);
    const pr = providerRank(pa) - providerRank(pb);
    if (pr !== 0) return pr;
    const provCmp = pa.localeCompare(pb);
    if (provCmp !== 0) return provCmp;
    return (ba?.bucketKey || a.bucketKey).localeCompare(bb?.bucketKey || b.bucketKey);
  }

  function dimValue(m: ObsModel, bMatch: ObsQuotaBucket | undefined, dim: ObsGroupDim): string {
    if (dim === 'slot') {
      if (m.slotLabel) return m.slotLabel;
      if (m.slotFamily) return m.slotFamily.replace(/^slot(\d+)$/i, 'Slot $1');
      return 'Other / Unslotted';
    }
    if (dim === 'provider') {
      const ep = D.effectiveProvider(m, bMatch);
      return ep.includes(':') ? baseProviderName(ep).toLowerCase() : ep;
    }
    if (dim === 'status') return m.status || 'unknown';
    if (dim === 'surface') return m.surface || bMatch?.surface || 'default';
    if (dim === 'scope') return bMatch?.sharingScope || (m.noLimit ? 'unthrottled' : 'configured');
    if (dim === 'regime') {
      const reg = D.resolveQuotaRegime(m, bMatch);
      return reg === 'shared_guardrail'
        ? 'Shared Guardrail'
        : reg === 'windowed_pool'
          ? 'Windowed Pool'
          : reg === 'rate_ceiling'
            ? 'Rate Ceiling'
            : reg === 'unmetered'
              ? 'Unmetered'
              : 'Quota Unknown';
    }
    if (dim === 'bucket') return bMatch?.displayName || m.bucketKey || m.bucketId || 'Other / Unbucketed';
    return 'All Models';
  }

  function compareBucketGroups(
    a: ObsModelGroup,
    b: ObsModelGroup,
    bucketByKey: Map<string, ObsQuotaBucket>,
    bucketById: Map<string, ObsQuotaBucket>,
    sortSpecs: ObsSortSpec[],
    nowMs: number,
    snap?: ObsNormalizedSnapshot,
  ): number {
    const aHasStar = a.models.some((m) => D.uiState.starredModels.has(m.id)) ? 1 : 0;
    const bHasStar = b.models.some((m) => D.uiState.starredModels.has(m.id)) ? 1 : 0;
    if (aHasStar !== bHasStar) return bHasStar - aHasStar;
    if (a.isFallback !== b.isFallback) return a.isFallback ? 1 : -1;
    if (a.models.length > 0 && b.models.length > 0) {
      return compareModelsMulti(
        a.models[0], b.models[0], bucketByKey, bucketById, sortSpecs, nowMs,
        a.bucket || undefined, b.bucket || undefined, snap,
      );
    }
    const specs = sortSpecs.length ? sortSpecs : D.DEFAULT_SORT;
    const ba = a.bucket || undefined;
    const bb = b.bucket || undefined;
    for (const s of specs) {
      const mul = s.dir === 'asc' ? 1 : -1;
      let cmp = 0;
      if (s.key === 'quota') {
        cmp = (ba?.noLimit ? 100.1 : (ba?.remainingPct ?? -1)) - (bb?.noLimit ? 100.1 : (bb?.remainingPct ?? -1));
      } else if (s.key === 'reset') {
        const va = ba?.noLimit ? null : (ba?.resetInMs ?? null);
        const vb = bb?.noLimit ? null : (bb?.resetInMs ?? null);
        if (va == null || vb == null) {
          if (va !== vb) return va == null ? 1 : -1;
        } else cmp = va - vb;
      } else if (s.key === 'burn') {
        cmp = (ba?.burnPctPerHr ?? -1) - (bb?.burnPctPerHr ?? -1);
      } else if (s.key === 'name') {
        cmp = cmpNumeric(a.title, b.title);
      }
      if (cmp !== 0) return cmp * mul;
    }
    return a.key.localeCompare(b.key);
  }

  function endpointSearchParts(m: ObsModel): string[] {
    const out: string[] = [];
    for (const ep of m.endpoints) {
      out.push(
        ep.surface, ep.url, ep.transport, ep.project, ep.targetId,
        ep.backingModel, ep.servingPath, ep.configPath, ep.status, ep.detail,
      );
    }
    return out;
  }

  const modelSearchBaseCache = new WeakMap<ObsModel, string>();
  const bucketSearchBaseCache = new WeakMap<ObsQuotaBucket, string>();

  function getModelSearchBase(m: ObsModel): string {
    let cached = modelSearchBaseCache.get(m);
    if (cached !== undefined) return cached;
    const epParts = endpointSearchParts(m);
    cached = [
      m.id, m.slug, m.displayName, m.provider, m.surface, m.bucketKey, m.bucketId,
      m.status, m.probeDetail, m.lastError, ...m.aliases, ...m.rewrites, ...m.droppedFrom, ...epParts,
    ].filter(Boolean).join(' ').toLowerCase();
    modelSearchBaseCache.set(m, cached);
    return cached;
  }

  function getBucketSearchBase(b: ObsQuotaBucket): string {
    let cached = bucketSearchBaseCache.get(b);
    if (cached !== undefined) return cached;
    cached = [b.surface, b.bucketKey, b.bucketId, b.displayName, b.sharingScope, b.provider]
      .filter(Boolean).join(' ').toLowerCase();
    bucketSearchBaseCache.set(b, cached);
    return cached;
  }

  function regimeAliases(regime: ObsQuotaRegime): string[] {
    if (regime === 'shared_guardrail') return ['shared_guardrail', 'guardrail'];
    if (regime === 'windowed_pool') return ['windowed_pool', 'pool'];
    if (regime === 'rate_ceiling') return ['rate_ceiling', 'rate'];
    if (regime === 'unmetered') return ['unmetered'];
    return ['unknown', 'unmeasured'];
  }

  function providerWithBase(ep: string): string[] {
    const out = [ep];
    const colon = ep.indexOf(':');
    if (colon > 0) out.push(ep.slice(0, colon).toLowerCase());
    return out;
  }

  function buildModelFilterFacets(snap: ObsNormalizedSnapshot): ImpFilterFacetDef[] {
    const providers = new Set<string>();
    const pools = new Set<string>();
    const slots = new Set<string>();
    const statuses = new Set<string>(['live', 'ready', 'degraded', 'overloaded', 'low', 'unavailable']);
    const tiers = new Set<string>();
    const surfaces = new Set<string>();
    const agents = new Set<string>();
    const models = new Set<string>();
    const bucketByKey = new Map(snap.buckets.map((b) => [b.bucketKey, b]));

    for (const b of snap.buckets) {
      const ep = D.effectiveProvider(undefined, b);
      if (ep) providers.add(ep);
      if (b.bucketKey) pools.add(b.bucketKey);
      if (b.displayName) pools.add(b.displayName);
      if (b.surface) surfaces.add(b.surface);
    }
    for (const m of snap.models) {
      const b = m.bucketKey ? bucketByKey.get(m.bucketKey) : undefined;
      const ep = D.effectiveProvider(m, b);
      if (ep) providers.add(ep);
      if (m.bucketKey) pools.add(m.bucketKey);
      if (m.slotFamily) slots.add(m.slotFamily);
      if (m.slotLabel) slots.add(m.slotLabel);
      if (m.status) statuses.add(m.status);
      if (m.tier || m.slotTier) tiers.add(m.tier || m.slotTier || '');
      if (m.surface || b?.surface) surfaces.add(m.surface || b?.surface || '');
      for (const s of m.surfaces) if (s) surfaces.add(s);
      for (const a of snap.agentsByModel.get(m.id) || []) if (a) agents.add(a);
      if (m.id) models.add(m.id);
    }
    for (const p of Array.from(providers)) {
      const colon = p.indexOf(':');
      if (colon > 0) providers.add(p.slice(0, colon).toLowerCase());
    }

    return [
      { key: 'provider', aliases: ['prov', 'backend'], label: 'Provider', values: Array.from(providers).sort() },
      { key: 'pool', aliases: ['bucket', 'bucket_key', 'b'], label: 'Pool', values: Array.from(pools).sort() },
      { key: 'slot', label: 'Slot', values: Array.from(slots).sort() },
      { key: 'regime', label: 'Regime', values: ['guardrail', 'pool', 'rate', 'unmetered', 'unknown', 'shared_guardrail', 'windowed_pool', 'rate_ceiling'] },
      { key: 'status', aliases: ['st', 'state'], label: 'Status', values: Array.from(statuses).sort() },
      { key: 'tier', label: 'Tier', values: Array.from(tiers).sort() },
      { key: 'surface', aliases: ['env', 'target'], label: 'Surface', values: Array.from(surfaces).sort() },
      { key: 'agent', label: 'Agent', values: Array.from(agents).sort() },
      { key: 'in', label: 'In', values: ['use', 'config', 'starred'] },
      { key: 'quota', label: 'Quota %' },
      { key: 'model', aliases: ['id', 'slug', 'name'], label: 'Model', values: Array.from(models).sort().slice(0, 40) },
    ];
  }

  function parseActiveQueryAst(snap: ObsNormalizedSnapshot): ImpFilterAst | null {
    const raw = D.uiState.query.trim();
    if (!raw) return null;
    return parseFilterQuery(raw, buildModelFilterFacets(snap)).ast;
  }

  function passesSelectedChips(
    m: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    snap: ObsNormalizedSnapshot,
  ): boolean {
    const chips = D.uiState.selectedChips;
    if (!chips.length) return true;
    for (const chip of chips) {
      if (chip === 'starred' && !D.uiState.starredModels.has(m.id)) return false;
      if (chip === 'in_config' && !m.inConfig) return false;
      if (chip === 'low_headroom' && !D.isFiniteLowQuotaModel(m, bMatch)) return false;
      if (chip === 'in_use') {
        const activeCount = snap.agentsByModel.get(m.id)?.length || 0;
        const loc = D.resolveLocalUsage(m, snap);
        if (activeCount === 0 && loc.requests === 0) return false;
      }
    }
    return true;
  }

  function matchesModelQuery(
    m: ObsModel,
    bMatch: ObsQuotaBucket | undefined,
    snap: ObsNormalizedSnapshot,
    ast: ImpFilterAst | null,
    bucketByKey: Map<string, ObsQuotaBucket>,
    sectionBucket?: ObsQuotaBucket,
  ): boolean {
    if (!passesSelectedChips(m, bMatch, snap)) return false;
    const raw = D.uiState.query.trim();
    if (!raw) return true;

    const scopeBucket = sectionBucket || bMatch;
    const ep = D.effectiveProvider(m, scopeBucket);
    const epLow = ep.toLowerCase();
    const providerVals = Array.from(new Set([...providerWithBase(ep), m.provider].filter(Boolean)));

    const regime = D.resolveQuotaRegime(m, scopeBucket);
    const cap429 = D.effectiveCapacity429Pct(m) ?? 0;
    const isUnavail = m.blocked || !m.available || D.isUnavailableStatus(m.status);
    const isLow = D.isLowOrIssueModel(m, scopeBucket, snap.nowMs);
    const statusVals = [
      m.status,
      isUnavail ? 'unavailable' : 'ready',
      D.isIssueStatus(m, snap.nowMs) ? 'degraded' : '',
      isLow ? 'low' : '',
      cap429 >= 5 ? 'overloaded' : '',
    ].filter(Boolean);

    const loc = D.resolveLocalUsage(m, snap);
    const activeAgents = snap.agentsByModel.get(m.id) || [];
    const inVals = [
      D.uiState.starredModels.has(m.id) ? 'starred' : '',
      m.inConfig ? 'config' : '',
      activeAgents.length > 0 || loc.requests > 0 ? 'use' : '',
    ].filter(Boolean);

    const poolVals = sectionBucket
      ? [sectionBucket.bucketKey, sectionBucket.bucketId, sectionBucket.displayName]
      : [
          m.bucketKey,
          m.bucketId,
          bMatch?.displayName || '',
          ...m.buckets,
          ...m.buckets.map((bk) => bucketByKey.get(bk)?.displayName || ''),
        ];
    const surfaceVals = sectionBucket
      ? [sectionBucket.surface || m.surface]
      : [
          m.surface || bMatch?.surface || '',
          ...m.surfaces,
          ...m.buckets.map((bk) => bucketByKey.get(bk)?.surface || ''),
        ];

    if (!ast) return true;
    const text = [
      getModelSearchBase(m),
      epLow,
      scopeBucket ? getBucketSearchBase(scopeBucket) : '',
      ...activeAgents,
      m.slotLabel,
      m.slotFamily,
      m.tier || '',
      m.slotTier,
    ]
      .filter(Boolean)
      .join(' ');
    const quotaVal = m.noLimit || scopeBucket?.noLimit ? 100 : (scopeBucket?.remainingPct ?? m.quotaPct ?? undefined);
    return evaluateFilterAst(ast, m, {
      text: () => text,
      facets: () => ({
        provider: providerVals,
        pool: poolVals,
        slot: [m.slotFamily, m.slotLabel].filter(Boolean),
        regime: regimeAliases(regime),
        status: statusVals,
        tier: [m.tier || '', m.slotTier].filter(Boolean),
        surface: surfaceVals,
        agent: activeAgents,
        in: inVals,
        quota: quotaVal ?? null,
        model: [m.id, m.slug, m.displayName, ...m.aliases, ...m.rewrites],
      }),
    });
  }

  function matchesBucketSummary(
    b: ObsQuotaBucket,
    ast: ImpFilterAst | null,
  ): boolean {
    if (D.uiState.selectedChips.length > 0) return false;
    const raw = D.uiState.query.trim();
    if (!raw || !ast) return true;
    const ep = D.effectiveProvider(undefined, b);
    return evaluateFilterAst(ast, b, {
      text: () => getBucketSearchBase(b),
      facets: () => ({
        provider: providerWithBase(ep),
        pool: [b.bucketKey, b.bucketId, b.displayName],
        surface: [b.surface],
        regime: regimeAliases(D.resolveQuotaRegime(undefined, b)),
      }),
    });
  }

  function collectModelBuckets(
    m: ObsModel,
    bucketByKey: Map<string, ObsQuotaBucket>,
    bucketById: Map<string, ObsQuotaBucket>,
  ): { primary: ObsQuotaBucket | undefined; list: ObsQuotaBucket[] } {
    const primary = resolveBucketForModel(m, bucketByKey, bucketById);
    const list: ObsQuotaBucket[] = [];
    const seen = new Set<string>();
    if (primary) {
      seen.add(primary.bucketKey);
      list.push(primary);
    }
    for (const bk of m.buckets) {
      const b = bucketByKey.get(bk);
      if (b && !seen.has(b.bucketKey)) {
        seen.add(b.bucketKey);
        list.push(b);
      }
    }
    return { primary, list };
  }

  function buildBucketGroups(
    snap: ObsNormalizedSnapshot,
    bucketByKey: Map<string, ObsQuotaBucket>,
    bucketById: Map<string, ObsQuotaBucket>,
    ast: ImpFilterAst | null,
  ): ObsModelGroup[] {
    const grouped = new Map<string, ObsModel[]>();
    const unbucketed: ObsModel[] = [];

    for (const m of snap.models) {
      const { list: targetBuckets } = collectModelBuckets(m, bucketByKey, bucketById);
      if (targetBuckets.length === 0) {
        if (!matchesModelQuery(m, undefined, snap, ast, bucketByKey)) continue;
        unbucketed.push(m);
        continue;
      }
      for (const b of targetBuckets) {
        const effM = resolveModelForBucket(m, b, snap.nowMs);
        if (!matchesModelQuery(effM, b, snap, ast, bucketByKey, b)) continue;
        const arr = grouped.get(b.bucketKey) || [];
        arr.push(effM);
        grouped.set(b.bucketKey, arr);
      }
    }

    const out: ObsModelGroup[] = [];
    for (const b of snap.buckets) {
      const models = grouped.get(b.bucketKey) || [];
      if (models.length) {
        models.sort((a, c) => compareModelsMulti(a, c, bucketByKey, bucketById, D.uiState.sortBy, snap.nowMs, b, b, snap));
        out.push({ key: b.bucketKey, title: b.displayName, subtitle: b.bucketKey, bucket: b, models, isFallback: false });
      } else if (matchesBucketSummary(b, ast)) {
        out.push({ key: b.bucketKey, title: b.displayName, subtitle: b.bucketKey, bucket: b, models: [], isFallback: false });
      }
    }

    if (unbucketed.length) {
      unbucketed.sort((a, b) => compareModelsMulti(a, b, bucketByKey, bucketById, D.uiState.sortBy, snap.nowMs, undefined, undefined, snap));
      const fbBucket: ObsQuotaBucket = {
        bucketKey: '__unbucketed__', bucketId: 'unbucketed',
        displayName: snap.buckets.length > 0 ? 'Other / Unbucketed Models' : 'Configured & Discovered Models',
        provider: '', surface: '', sharingScope: 'configured',
        capacity: null, capacityUnit: '', window: '', noLimit: false, sheddable: false, remainingFraction: null,
        remainingPct: null, usedPct: null, remainingUnitsEst: null, usedUnitsEst: null,
        resetTimeMs: null, resetInMs: null, burnPctPerHr: null, deltaPct: null,
        activeAgentsCount: 0, assignedAgentsCount: 0, rules: [], isFallback: true,
        aggregateReqs1h: null, aggregateRpm: null, aggregateThrottlePct: null, sourceLinks: [],
      };
      out.push({ key: '__unbucketed__', title: fbBucket.displayName, subtitle: '', bucket: fbBucket, models: unbucketed, isFallback: true });
    }
    return out.sort((a, b) => compareBucketGroups(a, b, bucketByKey, bucketById, D.uiState.sortBy, snap.nowMs, snap));
  }

  function computeFlatRowKey(entry: ObsFlatRowEntry): string {
    const effM = entry.model;
    const bMatch = entry.bucket;
    const lanes = entry.lanes || [];
    let rowSuffix = '';
    if (lanes.length > 0) {
      const laneProv = baseProviderName(D.effectiveProvider(lanes[0].model, lanes[0].bucket)).toLowerCase();
      const hasOtherProvider =
        effM.buckets.some((bk) => baseProviderName(bk).toLowerCase() !== laneProv) ||
        effM.surfaces.some((s) => baseProviderName(s).toLowerCase() !== laneProv);
      if (hasOtherProvider && laneProv) rowSuffix = `@${laneProv}`;
    } else if (effM.buckets.length > 1 || effM.surfaces.length > 1) {
      const t = bMatch?.surface || bMatch?.bucketKey || effM.surface || '';
      if (t) rowSuffix = `@${t}`;
    }
    return `${effM.id}${rowSuffix}`;
  }

  let cachedFlatSnap: ObsNormalizedSnapshot | null = null;
  let cachedFlatSortSig = '';
  let cachedFlatEntries: ObsFlatRowEntry[] = [];
  let cachedFlatFilterSig = '';
  let cachedFlatModelResult: {
    allEntries: ObsFlatRowEntry[];
    matchedEntries: ObsFlatRowEntry[];
    matchedByKey: Map<string, ObsFlatRowEntry>;
  } | null = null;
  let cachedBucketByKey: Map<string, ObsQuotaBucket> = new Map();
  let cachedBucketById: Map<string, ObsQuotaBucket> = new Map();

  function getCachedMaps(snap: ObsNormalizedSnapshot): {
    bucketByKey: Map<string, ObsQuotaBucket>;
    bucketById: Map<string, ObsQuotaBucket>;
  } {
    if (cachedFlatSnap === snap && cachedBucketByKey.size === snap.buckets.length) {
      return { bucketByKey: cachedBucketByKey, bucketById: cachedBucketById };
    }
    const bucketByKey = new Map(snap.buckets.map((b) => [b.bucketKey, b]));
    const bucketById = new Map<string, ObsQuotaBucket>();
    for (const b of snap.buckets) if (b.bucketId && !bucketById.has(b.bucketId)) bucketById.set(b.bucketId, b);
    cachedBucketByKey = bucketByKey;
    cachedBucketById = bucketById;
    return { bucketByKey, bucketById };
  }

  function dedupeProviderLanes(
    lanes: Array<{ model: ObsModel; bucket: ObsQuotaBucket }>,
  ): Array<{ model: ObsModel; bucket: ObsQuotaBucket }> {
    if (lanes.length <= 1) return lanes;
    const laneScopeKey = (b: ObsQuotaBucket): string => {
      const k = b.bucketKey.toLowerCase();
      const parts = k.split(':');
      return parts.length >= 3 ? parts.slice(2).join(':') : '';
    };
    const laneEnv = (m: ObsModel, b: ObsQuotaBucket): string => {
      const s = (b.surface || m.surface || '').toLowerCase();
      return s.includes(':') ? s.split(':').slice(1).join(':') : s;
    };
    const scopesByEnv = new Map<string, Set<string>>();
    for (const l of lanes) {
      const env = laneEnv(l.model, l.bucket);
      if (!env || env.includes('+')) continue;
      let set = scopesByEnv.get(env);
      if (!set) {
        set = new Set<string>();
        scopesByEnv.set(env, set);
      }
      set.add(laneScopeKey(l.bucket));
    }
    return lanes.filter((l) => {
      const env = laneEnv(l.model, l.bucket);
      if (!env.includes('+')) return true;
      const parts = env.split('+').map((s) => s.trim()).filter(Boolean);
      if (parts.length < 2) return true;
      const sc = laneScopeKey(l.bucket);
      const coveredExact = parts.every((p) => scopesByEnv.get(p)?.has(sc));
      const coveredAny = !sc && parts.every((p) => (scopesByEnv.get(p)?.size ?? 0) > 0);
      return !(coveredExact || coveredAny);
    });
  }

  function pushGroupedProviderLanes(
    out: ObsFlatRowEntry[],
    resolved: Array<{ model: ObsModel; bucket: ObsQuotaBucket }>,
    mergeLanes: boolean,
  ): void {
    if (!mergeLanes) {
      for (const item of resolved) out.push(item);
      return;
    }
    const lanedProviders = new Set<string>();
    for (const item of resolved) {
      const ep = D.effectiveProvider(item.model, item.bucket).toLowerCase();
      if (ep.includes(':')) lanedProviders.add(baseProviderName(ep));
    }
    const lanesByProv = new Map<string, Array<{ model: ObsModel; bucket: ObsQuotaBucket }>>();
    for (const item of resolved) {
      const base = baseProviderName(D.effectiveProvider(item.model, item.bucket)).toLowerCase();
      if (lanedProviders.has(base)) {
        let arr = lanesByProv.get(base);
        if (!arr) {
          arr = [];
          lanesByProv.set(base, arr);
        }
        arr.push(item);
      } else {
        out.push(item);
      }
    }
    for (const provLanes of lanesByProv.values()) {
      const dedupedLanes = dedupeProviderLanes(provLanes);
      dedupedLanes.sort((a, b) => {
        const pa = providerRank(D.effectiveProvider(a.model, a.bucket));
        const pb = providerRank(D.effectiveProvider(b.model, b.bucket));
        if (pa !== pb) return pa - pb;
        return a.bucket.bucketKey.localeCompare(b.bucket.bucketKey);
      });
      out.push({
        model: dedupedLanes[0].model,
        bucket: dedupedLanes[0].bucket,
        lanes: dedupedLanes,
      });
    }
  }

  function getAllSortedFlatEntries(snap: ObsNormalizedSnapshot): ObsFlatRowEntry[] {
    const sortSig =
      D.uiState.sortBy.map((s) => `${s.key}:${s.dir}`).join(',') +
      '|' +
      Array.from(D.uiState.starredModels).sort().join(',');
    if (cachedFlatSnap === snap && cachedFlatSortSig === sortSig) {
      return cachedFlatEntries;
    }
    const { bucketByKey, bucketById } = getCachedMaps(snap);
    const all: ObsFlatRowEntry[] = [];
    for (const m of snap.models) {
      const { list: targetBuckets } = collectModelBuckets(m, bucketByKey, bucketById);
      if (targetBuckets.length === 0) {
        all.push({ model: m, bucket: undefined });
        continue;
      }
      const resolved = targetBuckets.map((b) => ({
        model: resolveModelForBucket(m, b, snap.nowMs),
        bucket: b,
      }));
      pushGroupedProviderLanes(all, resolved, true);
    }
    all.sort((a, b) =>
      compareModelsMulti(a.model, b.model, bucketByKey, bucketById, D.uiState.sortBy, snap.nowMs, a.bucket, b.bucket, snap),
    );
    cachedFlatSnap = snap;
    cachedFlatSortSig = sortSig;
    cachedFlatEntries = all;
    cachedFlatModelResult = null;
    return all;
  }

  function getFlatTableModel(snap: ObsNormalizedSnapshot): {
    allEntries: ObsFlatRowEntry[];
    matchedEntries: ObsFlatRowEntry[];
    matchedByKey: Map<string, ObsFlatRowEntry>;
  } {
    const allEntries = getAllSortedFlatEntries(snap);
    const filterSig = `${cachedFlatSortSig}|${D.uiState.query}|${D.uiState.selectedChips.join(',')}`;
    if (cachedFlatSnap === snap && cachedFlatFilterSig === filterSig && cachedFlatModelResult) {
      return cachedFlatModelResult;
    }
    const ast = parseActiveQueryAst(snap);
    const { bucketByKey } = getCachedMaps(snap);
    const hasFilter = D.uiState.selectedChips.length > 0 || Boolean(D.uiState.query.trim());
    const matchedEntries: ObsFlatRowEntry[] = [];
    const matchedByKey = new Map<string, ObsFlatRowEntry>();

    if (!hasFilter) {
      for (const entry of allEntries) {
        matchedEntries.push(entry);
        matchedByKey.set(computeFlatRowKey(entry), entry);
      }
      cachedFlatFilterSig = filterSig;
      cachedFlatModelResult = { allEntries, matchedEntries, matchedByKey };
      return cachedFlatModelResult;
    }

    for (const entry of allEntries) {
      if (entry.lanes && entry.lanes.length > 0) {
        const subLanes = entry.lanes.filter((lane) =>
          matchesModelQuery(lane.model, lane.bucket, snap, ast, bucketByKey, lane.bucket),
        );
        if (subLanes.length > 0) {
          const effEntry: ObsFlatRowEntry =
            subLanes.length === entry.lanes.length
              ? entry
              : { model: subLanes[0].model, bucket: subLanes[0].bucket, lanes: subLanes };
          matchedEntries.push(effEntry);
          matchedByKey.set(computeFlatRowKey(effEntry), effEntry);
        }
      } else if (matchesModelQuery(entry.model, entry.bucket, snap, ast, bucketByKey, entry.bucket)) {
        matchedEntries.push(entry);
        matchedByKey.set(computeFlatRowKey(entry), entry);
      }
    }
    cachedFlatFilterSig = filterSig;
    cachedFlatModelResult = { allEntries, matchedEntries, matchedByKey };
    return cachedFlatModelResult;
  }

  function groupAndFilterSections(snap: ObsNormalizedSnapshot): ObsModelGroup[] {
    const cold = (window as unknown as { __IMP_MODELS_COLD?: { isColdLoading?: (r?: ObsStoreState | null) => boolean } }).__IMP_MODELS_COLD;
    if (snap.models.length === 0 && cold?.isColdLoading?.(D.uiState.cachedRaw)) {
      return [{
        key: '__skeleton__',
        title: 'Loading models…',
        subtitle: '',
        bucket: null,
        models: [],
        isFallback: true,
      }];
    }

    const ast = parseActiveQueryAst(snap);
    const { bucketByKey, bucketById } = getCachedMaps(snap);

    const dims = D.uiState.groupBy.length ? D.uiState.groupBy : D.DEFAULT_GROUP_BY;
    if (dims.length === 1 && dims[0] === 'bucket') {
      return buildBucketGroups(snap, bucketByKey, bucketById, ast);
    }

    if (dims.includes('flat')) {
      if (snap.models.length === 0) return [];
      const { matchedEntries } = getFlatTableModel(snap);
      return [{
        key: '__flat__',
        title: 'All Models (Flat)',
        subtitle: `${countUniqueModels(matchedEntries)} matched`,
        bucket: null,
        models: matchedEntries.map((x) => x.model),
        entries: matchedEntries,
        isFallback: true,
      }];
    }

    const mergeProviderLanes =
      (dims.includes('provider') || dims.includes('slot')) &&
      !dims.includes('surface') &&
      !dims.includes('status') &&
      !dims.includes('scope');

    const matched: ObsFlatRowEntry[] = [];
    for (const m of snap.models) {
      const { list: targetBuckets } = collectModelBuckets(m, bucketByKey, bucketById);
      if (targetBuckets.length === 0) {
        if (matchesModelQuery(m, undefined, snap, ast, bucketByKey)) matched.push({ model: m, bucket: undefined });
        continue;
      }
      const resolved: Array<{ model: ObsModel; bucket: ObsQuotaBucket }> = [];
      for (const b of targetBuckets) {
        const effM = resolveModelForBucket(m, b, snap.nowMs);
        if (!matchesModelQuery(effM, b, snap, ast, bucketByKey, b)) continue;
        resolved.push({ model: effM, bucket: b });
      }
      pushGroupedProviderLanes(matched, resolved, mergeProviderLanes);
    }

    const sortEntries = (list: ObsFlatRowEntry[]) =>
      list.sort((a, b) => compareModelsMulti(a.model, b.model, bucketByKey, bucketById, D.uiState.sortBy, snap.nowMs, a.bucket, b.bucket, snap));

    const dynGroups = new Map<string, ObsModelGroup>();
    for (const entry of matched) {
      const vals = dims.map((d) => dimValue(entry.model, entry.bucket, d));
      const gKey = `g:${dims.join(',')}:${vals.join('|')}`;
      let cur = dynGroups.get(gKey);
      if (!cur) {
        cur = {
          key: gKey,
          title: vals.join(' · '),
          subtitle: dims.map((d, i) => `${d}:${vals[i]}`).join(' · '),
          bucket: null,
          models: [],
          entries: [],
          isFallback: false,
        };
        dynGroups.set(gKey, cur);
      }
      cur.models.push(entry.model);
      cur.entries!.push(entry);
    }
    const groups = Array.from(dynGroups.values());
    const isSlotGroup = dims.length === 1 && dims[0] === 'slot';
    for (const grp of groups) {
      if (grp.entries) {
        sortEntries(grp.entries);
        grp.models = grp.entries.map((x) => x.model);
        if (isSlotGroup) {
          let sumMine1h = 0;
          let sumMine24h = 0;
          let sumTok24h = 0;
          let sumAll1h = 0;
          const seenIds = new Set<string>();
          for (const e of grp.entries) {
            if (seenIds.has(e.model.id)) continue;
            seenIds.add(e.model.id);
            const loc = D.resolveLocalUsage(e.model, snap);
            sumMine1h += e.model.myUsage?.w1h.requests ?? 0;
            sumMine24h += loc.requests;
            sumTok24h += loc.totalTokens;
            if (!e.model.aggregatePoolLevel && e.model.aggregateReqs1h != null) {
              sumAll1h += e.model.aggregateReqs1h;
            }
          }
          grp.subtitle = D.formatUsageSubtotal({
            mine1hReqs: sumMine1h,
            mine24hReqs: sumMine24h,
            mine24hTok: sumTok24h,
            all1hReqs: sumAll1h,
          });
        }
      }
    }
    return groups.sort((a, b) =>
      compareModelsMulti(
        a.models[0], b.models[0], bucketByKey, bucketById, D.uiState.sortBy, snap.nowMs,
        a.entries?.[0]?.bucket, b.entries?.[0]?.bucket, snap,
      ),
    );
  }

  function countUniqueModels(entries: ObsFlatRowEntry[]): number {
    const ids = new Set<string>();
    for (const entry of entries) {
      if (entry.model?.id) ids.add(entry.model.id);
    }
    return ids.size;
  }

  (window as unknown as { __IMP_MODELS_FLAT?: unknown }).__IMP_MODELS_FLAT = {
    getFlatTableModel,
    computeFlatRowKey,
    countUniqueModels,
    buildModelFilterFacets,
  };
  D.resolveBucketForModel = resolveBucketForModel;
  D.resolveModelForBucket = resolveModelForBucket;
  D.groupAndFilterSections = groupAndFilterSections;

}
