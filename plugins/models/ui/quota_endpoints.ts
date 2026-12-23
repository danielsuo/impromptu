// OSS-generic model endpoints projection, filtering & responsive panel for the Quota `Models` tab.
// Zero top-level DOM side effects so pure Node unit tests can import `quota_model.js` without HTMLElement.

import type {ImpBadge} from '@imp/components/badge';
import type {ImpButton} from '@imp/components/button';
import type {ImpMeter} from '@imp/components/meter';
import {
  type PageSearchTag,
  isSearchTagBody,
  sanitizeNodeSearchTag,
} from '@imp/components/omnibox_search';
import {
  formatNumber,
  formatPercent,
  formatSI,
  MISSING_VALUE,
} from '@imp/core/format';

import type {
  ProjectedBucket,
  ProjectedModel,
  ProjectedModelEndpoint,
  QuotaSnapshot,
  QuotaTone,
} from './quota_schema';
import {
  ACTIVE_AGENT_STATUSES,
  boolOf,
  cleanPercent,
  formatCompactPct,
  formatShortDuration,
  isRecord,
  nonNegNum,
  parseJsonRecord,
  posTimestamp,
  providerBucketIdKey,
  strOf,
  USAGE_5M_DANGER_PCT,
  USAGE_5M_WARN_PCT,
  WINDOW_5M_MS,
} from './quota_schema';

const EXITED_AGENT_STATUSES = new Set(['retired', 'exited', 'dead', 'reaped', 'terminated']);
const OFFLINE_AGENT_STATUSES = new Set(['offline', 'stopped']);

function unwrapAgentRow(raw: Readonly<Record<string, unknown>>): Readonly<Record<string, unknown>> {
  const fields = raw['fields'];
  return isRecord(fields) ? fields : raw;
}

function stripModelPrefix(raw: string): string {
  return raw.replace(/^model:/, '');
}

/**
 * Indexes live assigned and active agent counts by canonical model ID (excluding human actors,
 * retired/exited agents, and offline/stale ephemeral agents) so both primary and `slot:*` buckets
 * match the server-side observatory join.
 */
export function indexAgentModelCounts(
  agents: readonly Readonly<Record<string, unknown>>[] | undefined,
  models: readonly Readonly<Record<string, unknown>>[] | undefined,
  nowMs: number,
): { readonly active: Map<string, number>; readonly assigned: Map<string, number> } {
  const active = new Map<string, number>();
  const assigned = new Map<string, number>();
  if (!agents?.length) return { active, assigned };

  const exactId = new Map<string, string>();
  const aliasToId = new Map<string, string>();
  const provBareToId = new Map<string, string>();
  for (const raw of models ?? []) {
    const r = unwrapAgentRow(raw);
    const id = stripModelPrefix(strOf(r['id']));
    if (!id) continue;
    exactId.set(id, id);
    const slug = strOf(r['slug']);
    if (slug && !exactId.has(slug)) exactId.set(slug, id);
    const prov = strOf(r['provider']).toLowerCase();
    if (prov) {
      const bare = id.includes(':') ? id.slice(id.indexOf(':') + 1) : id;
      provBareToId.set(`${prov}:${bare}`, id);
      provBareToId.set(`${prov}:${id}`, id);
    }
    const meta = parseJsonRecord(r['meta']);
    for (const src of [r['aliases'], meta['aliases']]) {
      if (!Array.isArray(src)) continue;
      for (const a of src) {
        const key = strOf(a);
        if (key && !aliasToId.has(key)) aliasToId.set(key, id);
      }
    }
  }

  const resolveModelId = (needleRaw: string): string | null => {
    const needle = stripModelPrefix(needleRaw.trim());
    if (!needle) return null;
    const hit = exactId.get(needle) ?? aliasToId.get(needle);
    if (hit) return hit;
    const colon = needle.indexOf(':');
    const prov = colon > 0 ? needle.slice(0, colon).toLowerCase() : '';
    const afterColon = colon > 0 ? needle.slice(colon + 1) : needle;
    if (prov) {
      const ph = provBareToId.get(`${prov}:${afterColon}`) ?? exactId.get(afterColon) ?? aliasToId.get(afterColon);
      if (ph) return ph;
    }
    const slash = afterColon.lastIndexOf('/');
    if (slash > 0 && slash + 1 < afterColon.length) {
      const bare = afterColon.slice(slash + 1);
      const sh = (prov ? provBareToId.get(`${prov}:${bare}`) : undefined) ?? exactId.get(bare) ?? aliasToId.get(bare);
      if (sh) return sh;
    }
    return null;
  };

  const candidatesOf = (r: Readonly<Record<string, unknown>>, tags: readonly string[]): string[] => {
    const spec = isRecord(r['spec']) ? r['spec'] : null;
    const meta = parseJsonRecord(r['meta']);
    const out: string[] = [];
    const push = (v: unknown) => {
      const s = strOf(v);
      if (s && !out.includes(s)) out.push(s);
    };
    push(meta['resolved_model']);
    push(r['resolved_model']);
    push(meta['runtime_model']);
    push(r['runtime_model']);
    push(meta['active_model']);
    push(r['active_model']);
    push(r['model']);
    push(meta['model']);
    if (spec) push(spec['model']);
    for (const t of tags) {
      if (t.startsWith('model:')) push(t.slice(6));
    }
    push(meta['last_model']);
    const prov = strOf(r['provider']) || strOf(meta['provider']) || (spec ? strOf(spec['provider']) : '');
    if (!prov) return out;
    const withProv: string[] = [];
    for (const c of out) {
      if (!c.includes(':')) {
        const p = `${prov}:${c}`;
        if (!withProv.includes(p)) withProv.push(p);
      }
      if (!withProv.includes(c)) withProv.push(c);
    }
    return withProv;
  };

  const rowsById = new Map<string, { r: Readonly<Record<string, unknown>>; tags: string[] }>();
  const parsed: Array<{ id: string; r: Readonly<Record<string, unknown>>; tags: string[] }> = [];
  for (const raw of agents) {
    const r = unwrapAgentRow(raw);
    const rawId = strOf(r['id']) || strOf(r['name']);
    if (!rawId || rawId.startsWith('human:')) continue;
    const id = rawId.replace(/^agent:/, '');
    const tags = Array.isArray(r['tags']) ? r['tags'].map((t) => strOf(t)).filter(Boolean) : [];
    if (!id || rowsById.has(id) || strOf(r['actor_kind']) === 'human' || tags.includes('human')) continue;
    const entry = { id, r, tags };
    parsed.push(entry);
    rowsById.set(id, entry);
  }

  for (const { r, tags } of parsed) {
    const aMeta = parseJsonRecord(r['meta']);
    const liveStatus = strOf(r['live_status']).toLowerCase();
    const rawStatus = (strOf(r['status']) || strOf(r['state'])).toLowerCase();
    const metaStatus = strOf(aMeta['status']).toLowerCase();
    const lifecycle = strOf(r['lifecycle']).toLowerCase();
    const retired =
      boolOf(r['retired']) === true ||
      boolOf(aMeta['retired']) === true ||
      tags.includes('retired') ||
      lifecycle === 'ephemeral_retired' ||
      EXITED_AGENT_STATUSES.has(liveStatus) ||
      EXITED_AGENT_STATUSES.has(rawStatus) ||
      EXITED_AGENT_STATUSES.has(metaStatus);
    if (retired) continue;

    const ephemeral =
      boolOf(r['ephemeral']) === true ||
      boolOf(aMeta['ephemeral']) === true ||
      tags.includes('ephemeral') ||
      lifecycle === 'ephemeral_active';
    const offline =
      boolOf(r['offline']) === true ||
      boolOf(aMeta['offline']) === true ||
      boolOf(aMeta['manually_stopped']) === true ||
      tags.includes('offline') ||
      OFFLINE_AGENT_STATUSES.has(liveStatus) ||
      OFFLINE_AGENT_STATUSES.has(rawStatus) ||
      OFFLINE_AGENT_STATUSES.has(metaStatus);
    const hbMs = posTimestamp(r['heartbeat_ms']) ?? posTimestamp(aMeta['heartbeat_ms']) ?? posTimestamp(aMeta['last_turn_ms']);
    const stale =
      boolOf(r['stale']) === true ||
      liveStatus === 'stale' ||
      (hbMs !== null && nowMs - hbMs > WINDOW_5M_MS);
    const onlineFlag = boolOf(r['online']);
    const pagedOut = boolOf(aMeta['paged_out']) === true || tags.includes('paged_out');
    if (ephemeral && !pagedOut && (offline || stale || onlineFlag === false)) continue;

    let cands = candidatesOf(r, tags);
    if (cands.length === 0) {
      const parentId =
        (strOf(r['parent_agent_id']) || strOf(aMeta['parent_agent_id']) || strOf(aMeta['parent_actor_id'])).replace(/^agent:/, '') ||
        (tags.find((t) => t.startsWith('fork_of:'))?.slice(8) ?? '');
      const parent = parentId ? rowsById.get(parentId) : undefined;
      if (parent) cands = candidatesOf(parent.r, parent.tags);
    }
    if (cands.length === 0) continue;
    let model = '';
    for (const c of cands) {
      const resolved = resolveModelId(c);
      if (resolved) {
        model = resolved;
        break;
      }
    }
    if (!model) model = stripModelPrefix(cands[0]!);
    if (!model) continue;

    assigned.set(model, (assigned.get(model) ?? 0) + 1);
    if (offline || stale || onlineFlag === false) continue;
    const status = liveStatus || rawStatus || metaStatus;
    const activeTurn = boolOf(aMeta['active_turn']);
    const hasWorkingOn = Boolean(strOf(r['working_on']));
    const isActive = status ? ACTIVE_AGENT_STATUSES.has(status) : hasWorkingOn || activeTurn === true;
    if (isActive) {
      active.set(model, (active.get(model) ?? 0) + 1);
    }
  }
  return { active, assigned };
}

/** Visibility bucket filter for the Quota `Models` endpoints tab. */
export type ModelVisibilityFilter =
  | 'usable'
  | 'configured'
  | 'excluded'
  | 'all';

/** Normalized availability, quota-health, or exclusion status for a model endpoint row. */
export type ModelEndpointStatusKind =
  | 'live'
  | 'low'
  | 'danger'
  | 'cooldown'
  | 'exhausted'
  | 'blocked'
  | 'dropped'
  | 'deprecated'
  | 'excluded'
  | 'non_agent'
  | 'unsupported'
  | 'no_access'
  | 'dead'
  | 'unavailable';

/** Display badge metadata derived from a model's status, cooldown, and linked bucket health. */
export interface ModelStatusInfo {
  readonly kind: ModelEndpointStatusKind;
  readonly label: string;
  readonly tone: QuotaTone;
  readonly isExcluded: boolean;
  readonly isDropped: boolean;
  readonly dot: boolean;
}

/** Display-ready model endpoint row joined with its live quota bucket and fallback metadata. */
export interface ModelEndpointRow {
  readonly model: ProjectedModel;
  readonly bucket: ProjectedBucket | null;
  readonly status: ModelStatusInfo;
  readonly headroomPct: number | null;
  readonly headroomText: string;
  readonly headroomTone: QuotaTone;
  readonly headroomMode: 'remaining' | 'usage5m' | 'unmetered' | 'unknown';
  readonly poolLabel: string;
  readonly resetText: string;
  readonly freshnessText: string;
  readonly isStale: boolean;
  readonly windowExpired: boolean;
  readonly fallbackTarget: string | null;
  readonly droppedFrom: readonly string[];
  readonly reasonText: string | null;
  readonly surfaceText: string;
  readonly tierText: string;
  readonly endpointText: string;
  readonly contextText: string;
  readonly rateText: string;
  readonly throttleText: string | null;
  readonly staleInConfig: boolean;
  readonly searchBlob: string;
}

/** Per-provider total and usable model counts used for grouping and the provider filter. */
export interface ModelProviderCount {
  readonly id: string;
  readonly total: number;
  readonly usable: number;
}

/** Aggregate counts and pool freshness shown in the `Models` tab summary bar. */
export interface ModelEndpointsSummary {
  readonly total: number;
  readonly usable: number;
  readonly configured: number;
  readonly dropped: number;
  readonly droppedExcluded: number;
  readonly excluded: number;
  readonly unavailableInConfig: number;
  readonly providers: readonly ModelProviderCount[];
  readonly freshnessText: string;
  readonly hasStale: boolean;
}

/** Filter criteria accepted by `filterModelEndpoints`. */
export interface FilterModelEndpointsOptions {
  readonly query?: string;
  readonly provider?: string;
  readonly visibility?: ModelVisibilityFilter;
}

/** Callbacks and view state passed to `renderModelEndpointsPanel`. */
export interface RenderModelEndpointsOptions {
  readonly rows: readonly ModelEndpointRow[];
  readonly summary: ModelEndpointsSummary;
  readonly visibility: ModelVisibilityFilter;
  readonly readOnly: boolean;
  readonly offline?: boolean;
  readonly highlightedModelId: string | null;
  readonly collapsedProviders: ReadonlySet<string>;
  readonly onToggleProvider: (provider: string) => void;
  readonly onInspectModel: (
    bucketKey: string,
    modelId: string,
    opener: HTMLElement | null,
  ) => void;
  readonly onSetDefaultModel: (modelId: string) => void;
  readonly onShowUnavailableInConfig: () => void;
}

const EXCLUDED_STATUS_TOKENS = new Set([
  'dropped',
  'excluded',
  'dead',
  'retired',
  'deprecated',
  'retiring',
  'unsupported',
  'non_agent',
  'non-agent',
  'no_access',
  'no-access',
  'unavailable',
  'error',
  'all',
  'fallback',
]);

function strList(raw: unknown): readonly string[] {
  if (!Array.isArray(raw)) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const item of raw) {
    const s = strOf(item);
    if (s && !seen.has(s)) {
      seen.add(s);
      out.push(s);
    }
  }
  return out;
}

function parseArrowTarget(text: string | null): string | null {
  if (!text) return null;
  const match = /->\s*([^\s,;)]+)/.exec(text);
  const target = match?.[1]?.trim() ?? '';
  return target.length > 0 ? target : null;
}

/** Extracts generic endpoint, routing-rewrite, and aggregate rate metadata from a `models` Store row. */
export function parseModelEndpointMeta(
  row: Readonly<Record<string, unknown>>,
  meta: Readonly<Record<string, unknown>>,
): ProjectedModelEndpoint {
  const surfaces = strList(meta['surfaces']);
  const epSurfaces: string[] = [];
  const epSeen = new Set<string>();
  let endpointCount = 0;
  let epServing = '';
  let backingModel = '';
  let transport = '';
  if (Array.isArray(meta['endpoints'])) {
    for (const rawEp of meta['endpoints']) {
      if (!isRecord(rawEp)) continue;
      endpointCount += 1;
      const surf = strOf(rawEp['surface']);
      if (surf && !epSeen.has(surf)) {
        epSeen.add(surf);
        epSurfaces.push(surf);
      }
      if (!epServing) epServing = strOf(rawEp['serving_path']);
      if (!backingModel) backingModel = strOf(rawEp['backing_model']);
      if (!transport) transport = strOf(rawEp['transport']);
    }
  }
  const rewrites = strList(meta['rewrites']);
  const droppedFrom = strList(meta['dropped_from']);
  const probeDetail = strOf(row['probe_detail']) || null;
  const lastErr = strOf(row['last_error']) || null;
  const fallbackTarget =
    rewrites[0] ?? parseArrowTarget(probeDetail) ?? parseArrowTarget(lastErr);
  const isDropped =
    rewrites.length > 0 ||
    /\bdropped\s+(?:fallback|model|alias|in\s+favor)\b/i.test(
      probeDetail ?? '',
    ) ||
    (fallbackTarget !== null &&
      /\bdropped\b/i.test(`${probeDetail ?? ''} ${lastErr ?? ''}`));
  const servingPath =
    strOf(meta['serving_path_display']) ||
    strOf(meta['serving_path']) ||
    epServing ||
    null;

  return {
    surfaces,
    endpointSurfaces: epSurfaces,
    endpointCount,
    bucketDisplayName: strOf(row['bucket_display_name']) || null,
    metering: strOf(row['metering']) || null,
    probeDetail,
    rewrites,
    droppedFrom,
    fallbackTarget,
    isDropped,
    servingPath,
    backingModel: backingModel || null,
    transport: transport || null,
    aggregateRpm: nonNegNum(meta['aggregate_rpm']),
    aggregateThrottlePct: cleanPercent(meta['aggregate_throttle_pct']),
    sheddable: boolOf(meta['sheddable']) === true,
  };
}

function classifyModelStatus(
  m: ProjectedModel,
  bucket: ProjectedBucket | null,
): ModelStatusInfo {
  const raw = m.status.trim().toLowerCase();
  const ep = m.endpoint;
  const note = ep?.probeDetail ?? m.lastError ?? '';
  if (m.inCooldown) {
    const rem =
      m.cooldownRemainingMs !== null
        ? ` ${formatShortDuration(m.cooldownRemainingMs)}`
        : '';
    return {
      kind: 'cooldown',
      label: `Cooldown${rem}`,
      tone: 'danger',
      isExcluded: false,
      isDropped: false,
      dot: true,
    };
  }
  if (ep?.isDropped) {
    return {
      kind: 'dropped',
      label: 'Dropped',
      tone: m.inConfig ? 'danger' : 'warn',
      isExcluded: !m.available,
      isDropped: true,
      dot: true,
    };
  }
  if (
    raw === 'deprecated' ||
    (raw === 'unsupported' && /\b(eol|legacy|retir|deprecat)/i.test(note))
  ) {
    return {
      kind: 'deprecated',
      label: 'Retiring',
      tone: m.inConfig ? 'danger' : 'warn',
      isExcluded: true,
      isDropped: Boolean(ep?.fallbackTarget),
      dot: true,
    };
  }
  if (raw === 'dead') {
    return {
      kind: 'dead',
      label: 'Retired',
      tone: m.inConfig ? 'danger' : 'neutral',
      isExcluded: true,
      isDropped: false,
      dot: m.inConfig,
    };
  }
  if (raw === 'non_agent') {
    return {
      kind: 'non_agent',
      label: 'Non-agent',
      tone: 'neutral',
      isExcluded: true,
      isDropped: false,
      dot: false,
    };
  }
  if (raw === 'excluded') {
    return {
      kind: 'excluded',
      label: 'Excluded',
      tone: m.inConfig ? 'danger' : 'neutral',
      isExcluded: true,
      isDropped: false,
      dot: m.inConfig,
    };
  }
  if (raw === 'unsupported') {
    return {
      kind: 'unsupported',
      label: 'Unsupported',
      tone: m.inConfig ? 'danger' : 'neutral',
      isExcluded: true,
      isDropped: false,
      dot: m.inConfig,
    };
  }
  if (raw === 'no_access') {
    return {
      kind: 'no_access',
      label: 'No access',
      tone: m.inConfig ? 'danger' : 'neutral',
      isExcluded: true,
      isDropped: false,
      dot: m.inConfig,
    };
  }
  if (
    raw === 'exhausted' ||
    raw === '429_exhausted' ||
    bucket?.health === 'exhausted'
  ) {
    return {
      kind: 'exhausted',
      label: 'Exhausted',
      tone: 'danger',
      isExcluded: false,
      isDropped: false,
      dot: true,
    };
  }
  if (bucket?.health === 'blocked') {
    return {
      kind: 'blocked',
      label: 'Blocked',
      tone: 'danger',
      isExcluded: false,
      isDropped: false,
      dot: true,
    };
  }
  if (!m.available || raw === 'error' || raw === 'unavailable') {
    return {
      kind: 'unavailable',
      label: raw === 'error' ? 'Error' : 'Unavailable',
      tone: 'danger',
      isExcluded: true,
      isDropped: false,
      dot: true,
    };
  }
  if (bucket?.health === 'danger') {
    return {
      kind: 'danger',
      label: 'Critical',
      tone: 'danger',
      isExcluded: false,
      isDropped: false,
      dot: true,
    };
  }
  if (raw === 'low' || bucket?.health === 'warn') {
    return {
      kind: 'low',
      label: 'Low',
      tone: 'warn',
      isExcluded: false,
      isDropped: false,
      dot: true,
    };
  }
  return {
    kind: 'live',
    label: 'Live',
    tone: 'ok',
    isExcluded: false,
    isDropped: false,
    dot: true,
  };
}

function formatRpm(rpm: number): string {
  if (rpm < 1) return `${formatNumber(rpm, {maxDecimals: 2})} rpm`;
  if (rpm < 100) return `${formatNumber(rpm, {maxDecimals: 1})} rpm`;
  return `${formatSI(rpm)} rpm`;
}

function compactReason(
  raw: string | null,
  fallbackTarget: string | null,
): string | null {
  if (!raw) return null;
  let clean = raw.trim();
  if (fallbackTarget) {
    clean = clean.replace(/\s*->\s*[^\s,;)]+/, '').trim();
    if (/^dropped fallback$/i.test(clean)) return 'dropped fallback';
  }
  return clean || null;
}

/**
 * Resolves each `ProjectedModel` against its linked `ProjectedBucket` (preserving provider isolation).
 * When a model binds multiple quota profiles (`model.bucketKeys`) or an `unmetered` surface
 * profile alongside a shared-slot guardrail, returns the governing metered profile.
 */
export function resolveModelBucket(
  model: ProjectedModel,
  byKey: ReadonlyMap<string, ProjectedBucket>,
  byProvId: ReadonlyMap<string, ProjectedBucket>,
  bySlot: ReadonlyMap<string, ProjectedBucket>,
): ProjectedBucket | null {
  const primary =
    (model.explicitBucketKey
      ? byKey.get(model.explicitBucketKey)
      : undefined) ??
    (model.bucketId
      ? byProvId.get(providerBucketIdKey(model.provider, model.bucketId))
      : undefined) ??
    null;
  let bestMetered: ProjectedBucket | null =
    primary !== null && primary.hasMeteredConstraint && !primary.isUnmetered ? primary : null;
  for (const key of model.bucketKeys) {
    const cand = byKey.get(key);
    if (!cand || cand === bestMetered || cand.isUnmetered || !cand.hasMeteredConstraint) continue;
    if (bestMetered === null || cand.sortRank < bestMetered.sortRank) {
      bestMetered = cand;
    }
  }
  if (bestMetered !== null) return bestMetered;
  const slotHit = model.slotId ? (bySlot.get(model.slotId) ?? null) : null;
  if (
    slotHit !== null &&
    (primary === null || primary.isUnmetered || !primary.hasMeteredConstraint)
  ) {
    return slotHit;
  }
  return primary;
}

/** Joins `snapshot.models` with live `snapshot.buckets` into sorted, display-ready endpoint rows. */
export function projectModelEndpoints(
  snapshot: QuotaSnapshot,
): readonly ModelEndpointRow[] {
  const byKey = new Map<string, ProjectedBucket>();
  const byProvId = new Map<string, ProjectedBucket>();
  const bySlot = new Map<string, ProjectedBucket>();
  for (const b of snapshot.buckets) {
    byKey.set(b.bucketKey, b);
    byProvId.set(providerBucketIdKey(b.provider, b.bucketId), b);
    const sid =
      b.guardrail?.slotId ||
      (b.bucketKey.startsWith('slot:') ? b.bucketKey.slice(5) : '');
    if (sid) bySlot.set(sid, b);
  }

  const rows: ModelEndpointRow[] = [];
  for (const m of snapshot.models) {
    const ep = m.endpoint;
    const bucket = resolveModelBucket(m, byKey, byProvId, bySlot);
    const status = classifyModelStatus(m, bucket);

    let headroomPct: number | null = null;
    let headroomText = MISSING_VALUE;
    let headroomTone: QuotaTone = 'neutral';
    let headroomMode: ModelEndpointRow['headroomMode'] = 'unknown';

    if (
      bucket?.isUnmetered === true ||
      (m.noLimit && (!bucket || !bucket.hasMeteredConstraint))
    ) {
      headroomText = 'Unmetered';
      headroomMode = 'unmetered';
    } else if (bucket) {
      headroomTone =
        bucket.severity === 'danger'
          ? 'danger'
          : bucket.severity === 'warn'
            ? 'warn'
            : 'ok';
      if (bucket.windowExpired) {
        headroomText = MISSING_VALUE;
        headroomTone = 'warn';
      } else if (bucket.remainingPct !== null) {
        headroomPct = bucket.remainingPct;
        headroomText = bucket.remainingText;
        headroomMode = 'remaining';
      } else if (bucket.maxUsage5mPct !== null) {
        headroomPct = Math.min(100, Math.max(0, bucket.maxUsage5mPct));
        headroomText = bucket.remainingText;
        headroomMode = 'usage5m';
      } else if (bucket.bindingConstraint?.remainingPct != null) {
        headroomPct = bucket.bindingConstraint.remainingPct;
        headroomText = bucket.remainingText;
        headroomMode = 'remaining';
      } else if (
        bucket.constraints.some((c) => c.kind === 'rate_limit') &&
        bucket.utilizationPct15m !== null
      ) {
        headroomPct = Math.max(0, 100 - bucket.utilizationPct15m);
        headroomText = bucket.remainingText;
        headroomMode = 'remaining';
      } else {
        headroomText = bucket.remainingText || MISSING_VALUE;
        headroomTone = 'neutral';
      }
    } else if (m.quotaPct !== null) {
      headroomPct = m.quotaPct;
      headroomText = formatCompactPct(m.quotaPct);
      headroomTone =
        m.quotaPct <= 0 ? 'danger' : m.quotaPct <= 15 ? 'warn' : 'ok';
      headroomMode = 'remaining';
    }

    const poolLabel =
      bucket?.displayName || ep?.bucketDisplayName || m.bucketId || '';
    const windowExpired = Boolean(bucket?.windowExpired);
    const isStale = Boolean(bucket?.isStale);
    const resetText =
      bucket && !windowExpired && bucket.resetText !== MISSING_VALUE
        ? bucket.resetText
        : '';
    const freshnessText =
      bucket && bucket.freshnessText !== MISSING_VALUE
        ? bucket.freshnessText
        : '';

    const fallbackTarget = ep?.fallbackTarget ?? null;
    const droppedFrom = ep?.droppedFrom ?? [];
    const reasonText =
      status.isExcluded || status.isDropped || !m.available
        ? compactReason(ep?.probeDetail ?? m.lastError, fallbackTarget)
        : null;

    const surfaceText =
      ep && ep.endpointSurfaces.length > 0
        ? ep.endpointSurfaces.join(', ')
        : m.surface || m.provider;
    const tierParts = [m.tier];
    if (ep?.sheddable) tierParts.push('sheddable');
    const tierText = tierParts.filter(Boolean).join(' · ');

    const epParts: string[] = [];
    if (ep?.servingPath) epParts.push(ep.servingPath);
    else if (ep?.backingModel && ep.backingModel !== m.id) {
      epParts.push(ep.backingModel);
    }
    if (ep?.transport) epParts.push(ep.transport);
    const endpointText = epParts.join(' · ');

    const ctxParts: string[] = [];
    if (m.maxTokens !== null && m.maxTokens > 0) {
      ctxParts.push(`${formatSI(m.maxTokens)} ctx`);
    }
    if (m.maxOutputTokens !== null && m.maxOutputTokens > 0) {
      ctxParts.push(`${formatSI(m.maxOutputTokens)} out`);
    }
    const cost =
      m.costShorthand && m.costShorthand.toUpperCase() !== 'NO_LIMIT'
        ? m.costShorthand
        : '';
    if (ctxParts.length === 0 && cost) ctxParts.push(cost);
    const contextText = ctxParts.join(' · ') || MISSING_VALUE;

    const rateParts: string[] = [];
    if (m.activeAgents > 0) {
      rateParts.push(`${formatNumber(m.activeAgents)} active`);
    }
    if (m.requestsWindow > 0) {
      rateParts.push(`${formatSI(m.requestsWindow)} req`);
    }
    if (
      ep?.aggregateRpm !== null &&
      ep?.aggregateRpm !== undefined &&
      ep.aggregateRpm > 0
    ) {
      rateParts.push(formatRpm(ep.aggregateRpm));
    }
    if (m.maxTokens !== null && m.maxTokens > 0 && cost) rateParts.push(cost);
    const rateText = rateParts.join(' · ');

    const throttleText =
      ep?.aggregateThrottlePct !== null &&
      ep?.aggregateThrottlePct !== undefined &&
      ep.aggregateThrottlePct > 0
        ? `${formatPercent(ep.aggregateThrottlePct / 100, {maxDecimals: 1})} 429`
        : null;

    const staleInConfig = m.inConfig && (status.isExcluded || status.isDropped);

    const searchBlob = [
      m.id,
      m.displayName,
      m.provider,
      m.tier,
      m.surface,
      surfaceText,
      poolLabel,
      m.bucketId ?? '',
      bucket?.bucketKey ?? '',
      status.kind,
      status.label,
      fallbackTarget ?? '',
      reasonText ?? '',
      endpointText,
      ep?.backingModel ?? '',
      ...m.aliases,
      ...(ep?.surfaces ?? []),
      ...droppedFrom,
    ]
      .join(' ')
      .toLowerCase();

    rows.push({
      model: m,
      bucket,
      status,
      headroomPct,
      headroomText,
      headroomTone,
      headroomMode,
      poolLabel,
      resetText,
      freshnessText,
      isStale,
      windowExpired,
      fallbackTarget,
      droppedFrom,
      reasonText,
      surfaceText,
      tierText,
      endpointText,
      contextText,
      rateText,
      throttleText,
      staleInConfig,
      searchBlob,
    });
  }

  rows.sort(compareEndpointRows);
  return rows;
}

function compareEndpointRows(a: ModelEndpointRow, b: ModelEndpointRow): number {
  if (a.model.isDefault !== b.model.isDefault) {
    return a.model.isDefault ? -1 : 1;
  }
  if (a.model.activeAgents !== b.model.activeAgents) {
    return b.model.activeAgents - a.model.activeAgents;
  }
  if (a.status.isExcluded !== b.status.isExcluded) {
    return a.status.isExcluded ? 1 : -1;
  }
  if (a.staleInConfig !== b.staleInConfig) return a.staleInConfig ? -1 : 1;
  if (a.model.inConfig !== b.model.inConfig) return a.model.inConfig ? -1 : 1;
  if (a.model.isFallback !== b.model.isFallback) {
    return a.model.isFallback ? -1 : 1;
  }
  if (a.model.requestsWindow !== b.model.requestsWindow) {
    return b.model.requestsWindow - a.model.requestsWindow;
  }
  return a.model.id.localeCompare(b.model.id);
}

/** Computes summary counts and ordered provider buckets across all projected model endpoints. */
export function summarizeModelEndpoints(
  snapshot: QuotaSnapshot,
  rows: readonly ModelEndpointRow[],
): ModelEndpointsSummary {
  let usable = 0;
  let configured = 0;
  let dropped = 0;
  let droppedExcluded = 0;
  let excluded = 0;
  let unavailableInConfig = 0;
  const provMap = new Map<
    string,
    {total: number; usable: number; hasDefault: boolean; active: number}
  >();

  for (const r of rows) {
    const isUsable = !r.status.isExcluded;
    if (isUsable) usable += 1;
    else excluded += 1;
    if (r.status.isDropped) {
      dropped += 1;
      if (!isUsable) droppedExcluded += 1;
    }
    if (r.model.inConfig) configured += 1;
    if (r.staleInConfig) unavailableInConfig += 1;
    let p = provMap.get(r.model.provider);
    if (!p) {
      p = {total: 0, usable: 0, hasDefault: false, active: 0};
      provMap.set(r.model.provider, p);
    }
    p.total += 1;
    if (isUsable) p.usable += 1;
    if (r.model.isDefault) p.hasDefault = true;
    p.active += r.model.activeAgents;
  }

  const providers = [...provMap.entries()]
    .sort((a, b) => {
      if (a[1].hasDefault !== b[1].hasDefault) return a[1].hasDefault ? -1 : 1;
      if (a[1].active > 0 !== b[1].active > 0) return a[1].active > 0 ? -1 : 1;
      if (a[1].usable > 0 !== b[1].usable > 0) return a[1].usable > 0 ? -1 : 1;
      if (a[1].usable !== b[1].usable) return b[1].usable - a[1].usable;
      return a[0].localeCompare(b[0]);
    })
    .map(([id, v]) => ({id, total: v.total, usable: v.usable}));

  const freshnessText =
    snapshot.kpi.freshnessValue && snapshot.kpi.freshnessValue !== MISSING_VALUE
      ? `${snapshot.kpi.freshnessValue} pools fresh`
      : '';
  return {
    total: rows.length,
    usable,
    configured,
    dropped,
    droppedExcluded,
    excluded,
    unavailableInConfig,
    providers,
    freshnessText,
    hasStale:
      snapshot.kpi.stalePools > 0 ||
      rows.some((r) => r.isStale || r.windowExpired),
  };
}

function matchesModelStatusToken(r: ModelEndpointRow, val: string): boolean {
  if (val === 'all') return true;
  if (
    val === 'usable' ||
    val === 'available' ||
    val === 'healthy' ||
    val === 'ok'
  ) {
    return !r.status.isExcluded && r.model.healthy;
  }
  if (val === 'dropped') return r.status.isDropped;
  if (val === 'fallback') {
    return r.model.isFallback || r.fallbackTarget !== null;
  }
  if (val === 'excluded') return r.status.isExcluded;
  if (val === 'stale') return r.isStale || r.windowExpired;
  if (val === 'warn') return r.status.tone === 'warn';
  if (val === 'danger' || val === 'critical') return r.status.tone === 'danger';
  if (val === 'retiring') return r.status.kind === 'deprecated';
  if (val === 'retired') return r.status.kind === 'dead';
  if (val === 'non-agent') return r.status.kind === 'non_agent';
  if (val === 'no-access') return r.status.kind === 'no_access';
  if (val === 'unmetered') return r.headroomMode === 'unmetered';
  return r.status.kind === val || r.model.status.toLowerCase() === val;
}

/** Declared `#<tag>` facets surfaced by `models.quota` in omnibox `#` and `?` search. */
export const QUOTA_SEARCH_TAGS: readonly PageSearchTag[] = Object.freeze([
  {tag: 'healthy', description: 'Healthy usable endpoints', icon: 'check-circle', alwaysShow: true},
  {tag: 'configured', description: 'Models in config', icon: 'settings', alwaysShow: true},
  {tag: 'warn', description: 'Warning headroom or status', icon: 'alert-triangle', alwaysShow: true},
  {tag: 'danger', description: 'Critical or exhausted status', icon: 'x-circle', alwaysShow: true},
  {tag: 'stale', description: 'Stale or expired telemetry', icon: 'alert-circle'},
  {tag: 'fallback', description: 'Fallback model or target', icon: 'refresh-cw'},
  {tag: 'excluded', description: 'Excluded endpoints', icon: 'eye-off'},
  {tag: 'dropped', description: 'Dropped endpoints', icon: 'x-circle'},
  {tag: 'unmetered', description: 'Unmetered endpoints', icon: 'gauge'},
  {tag: 'default', description: 'Default model', icon: 'check'},
  {tag: 'pool:slot', description: 'Shared-slot pool endpoints', icon: 'gauge'},
  {tag: 'pool:per-user', description: 'Per-user pool endpoints', icon: 'gauge'},
]);

/** Collects canonical lowercase `#` search tags for a projected Quota model endpoint row. */
export function collectModelEndpointSearchTags(r: ModelEndpointRow): readonly string[] {
  const out = new Set<string>();
  if (!r.status.isExcluded && r.model.healthy) out.add('healthy');
  if (r.model.inConfig) out.add('configured');
  if (r.model.isDefault) out.add('default');
  if (r.status.tone === 'warn') out.add('warn');
  if (r.status.tone === 'danger') out.add('danger');
  if (r.isStale || r.windowExpired) out.add('stale');
  if (r.model.isFallback || r.fallbackTarget !== null) out.add('fallback');
  if (r.status.isExcluded) out.add('excluded');
  if (r.status.isDropped) out.add('dropped');
  if (r.headroomMode === 'unmetered') out.add('unmetered');
  if (r.model.slotId || r.bucket?.scopeCategory === 'shared-slot') out.add('pool:slot');
  if (r.bucket?.scopeCategory === 'per-user') out.add('pool:per-user');
  const prov = sanitizeNodeSearchTag(`provider:${r.model.provider}`);
  if (prov) out.add(prov);
  return [...out];
}

/** Filters model endpoint rows by visibility, provider, structured tokens, and free text. */
export function filterModelEndpoints(
  rows: readonly ModelEndpointRow[],
  opts?: FilterModelEndpointsOptions,
): readonly ModelEndpointRow[] {
  const provider = (opts?.provider ?? '').trim().toLowerCase();
  const visibility: ModelVisibilityFilter = opts?.visibility ?? 'usable';
  const rawQuery = (opts?.query ?? '').trim();
  const tokens = rawQuery ? rawQuery.split(/\s+/).filter(Boolean) : [];
  const preds: Array<(r: ModelEndpointRow) => boolean> = [];
  let queryTargetsExcluded = false;

  for (const tok of tokens) {
    let lower = tok.toLowerCase();
    if (lower.startsWith('#') && isSearchTagBody(lower.slice(1))) {
      const tag = lower.slice(1);
      if (EXCLUDED_STATUS_TOKENS.has(tag)) queryTargetsExcluded = true;
      if (!tag.includes(':') || tag.startsWith('provider:') || tag === 'pool:slot' || tag === 'pool:per-user') {
        preds.push((r) => collectModelEndpointSearchTags(r).includes(tag));
        continue;
      }
      lower = tag;
    }
    const colon = lower.indexOf(':');
    if (colon > 0 && colon < lower.length - 1) {
      const key = lower.slice(0, colon);
      const val = lower.slice(colon + 1);
      if (key === 'provider' || key === 'backend') {
        preds.push((r) => r.model.provider.toLowerCase().includes(val));
        continue;
      }
      if (key === 'status') {
        if (EXCLUDED_STATUS_TOKENS.has(val)) queryTargetsExcluded = true;
        preds.push((r) => matchesModelStatusToken(r, val));
        continue;
      }
      if (key === 'tier') {
        preds.push((r) => r.model.tier.toLowerCase().includes(val));
        continue;
      }
      if (key === 'surface') {
        preds.push(
          (r) =>
            r.surfaceText.toLowerCase().includes(val) ||
            r.model.surface.toLowerCase().includes(val),
        );
        continue;
      }
      if (key === 'pool' || key === 'bucket') {
        preds.push((r) =>
          val === 'slot' || val === 'slots' || val === 'shared-slot'
            ? Boolean(
                r.model.slotId || r.bucket?.scopeCategory === 'shared-slot',
              )
            : val === 'model' || val === 'models' || val === 'per-user'
              ? r.bucket?.scopeCategory === 'per-user'
              : r.poolLabel.toLowerCase().includes(val) ||
                (r.model.bucketId?.toLowerCase().includes(val) ?? false) ||
                (r.bucket?.bucketKey.toLowerCase().includes(val) ?? false),
        );
        continue;
      }
      if (key === 'constraint') {
        preds.push((r) =>
          r.bucket
            ? r.bucket.constraints.some((c) => c.kind === val)
            : r.model.noLimit && val === 'unmetered',
        );
        continue;
      }
      if (key === 'model') {
        preds.push(
          (r) =>
            r.model.id.toLowerCase().includes(val) ||
            r.model.displayName.toLowerCase().includes(val) ||
            r.model.aliases.some((a) => a.toLowerCase().includes(val)),
        );
        continue;
      }
      if (key === 'config' || key === 'configured') {
        const want = val === 'yes' || val === 'true' || val === '1';
        preds.push((r) => r.model.inConfig === want);
        continue;
      }
      if (key === 'dropped') {
        const want = val === 'yes' || val === 'true' || val === '1';
        if (want) queryTargetsExcluded = true;
        preds.push((r) => r.status.isDropped === want);
        continue;
      }
    }
    preds.push((r) => r.searchBlob.includes(lower));
  }

  return rows.filter((r) => {
    if (provider && r.model.provider.toLowerCase() !== provider) return false;
    if (visibility === 'configured' && !r.model.inConfig) return false;
    if (
      visibility === 'excluded' &&
      !r.status.isExcluded &&
      !r.status.isDropped
    ) {
      return false;
    }
    if (visibility === 'usable' && !queryTargetsExcluded && r.status.isExcluded) {
      return false;
    }
    return preds.every((fn) => fn(r));
  });
}

/** Fast value fingerprint so unchanged SSE/refresh ticks preserve live DOM nodes and focus. */
export function modelEndpointsSignature(
  rows: readonly ModelEndpointRow[],
  summary: ModelEndpointsSummary,
  opts: {
    readonly visibility: ModelVisibilityFilter;
    readonly readOnly: boolean;
    readonly offline?: boolean;
    readonly highlightedModelId: string | null;
    readonly collapsedProviders: ReadonlySet<string>;
  },
): string {
  const parts: string[] = [
    `${opts.visibility}|${opts.readOnly ? 1 : 0}|${opts.offline ? 1 : 0}|${opts.highlightedModelId ?? ''}|${[...opts.collapsedProviders].sort().join(',')}`,
    `${summary.total}|${summary.usable}|${summary.configured}|${summary.dropped}|${summary.droppedExcluded}|${summary.excluded}|${summary.unavailableInConfig}|${summary.freshnessText}|${summary.hasStale ? 1 : 0}`,
  ];
  for (const r of rows) {
    const m = r.model;
    parts.push(
      `${m.id}\x01${m.provider}\x01${m.displayName}\x01${m.isDefault ? 1 : 0}${m.isFallback ? 1 : 0}${m.inConfig ? 1 : 0}${m.healthy ? 1 : 0}\x01${r.status.kind}:${r.status.label}:${r.status.tone}\x01${r.headroomText}:${r.headroomPct ?? ''}:${r.headroomTone}\x01${r.poolLabel}\x01${r.resetText}\x01${r.freshnessText}\x01${r.isStale ? 1 : 0}${r.windowExpired ? 1 : 0}\x01${r.fallbackTarget ?? ''}\x01${r.droppedFrom.length}\x01${r.reasonText ?? ''}\x01${r.surfaceText}\x01${r.tierText}\x01${r.endpointText}\x01${r.contextText}\x01${r.rateText}\x01${r.throttleText ?? ''}\x01${r.bucket?.bucketKey ?? ''}`,
    );
  }
  return parts.join('\n');
}

function el<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  part: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = doc.createElement(tag);
  node.setAttribute('data-part', part);
  if (text !== undefined) node.textContent = text;
  return node;
}

function badge(
  doc: Document,
  text: string,
  tone: QuotaTone | 'accent',
  opts?: {
    readonly dot?: boolean;
    readonly outline?: boolean;
    readonly title?: string;
  },
): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.setAttribute('size', 'sm');
  b.setAttribute('tone', tone);
  if (opts?.dot) b.setAttribute('dot', '');
  if (opts?.outline) b.setAttribute('variant', 'outline');
  if (opts?.title) b.title = opts.title;
  b.textContent = text;
  return b;
}

function renderEndpointRow(
  doc: Document,
  row: ModelEndpointRow,
  opts: RenderModelEndpointsOptions,
): HTMLElement {
  const m = row.model;
  const card = el(doc, 'article', 'ep-row');
  card.dataset['modelId'] = m.id;
  card.dataset['provider'] = m.provider;
  card.dataset['status'] = row.status.kind;
  if (row.bucket) card.dataset['bucketKey'] = row.bucket.bucketKey;
  if (row.status.isExcluded) card.setAttribute('data-excluded', '');
  if (opts.highlightedModelId === m.id) {
    card.setAttribute('data-highlighted', '');
  }

  // 1. Model ID, role badges, and alias / endpoint / fallback subtitle.
  const ident = el(doc, 'div', 'ep-ident');
  const identTop = el(doc, 'div', 'ep-ident-top');
  if (row.bucket) {
    const btn = el(doc, 'button', 'model-row-btn');
    btn.type = 'button';
    btn.dataset['bucketKey'] = row.bucket.bucketKey;
    btn.dataset['modelId'] = m.id;
    btn.title = m.displayName !== m.id ? `${m.id} (${m.displayName})` : m.id;
    btn.append(el(doc, 'span', 'ep-id', m.id));
    const bk = row.bucket.bucketKey;
    btn.addEventListener('click', () => opts.onInspectModel(bk, m.id, btn));
    identTop.append(btn);
  } else {
    const idSpan = el(doc, 'span', 'ep-id', m.id);
    idSpan.title = m.displayName !== m.id ? `${m.id} (${m.displayName})` : m.id;
    identTop.append(idSpan);
  }
  if (m.isDefault) identTop.append(badge(doc, 'Default', 'accent'));
  if (m.isFallback) {
    const fbBadge = badge(doc, 'Fallback', 'neutral');
    fbBadge.dataset['part'] = 'ep-badge-syntax';
    identTop.append(fbBadge);
  }
  if (row.staleInConfig) {
    identTop.append(
      badge(doc, 'In config', 'danger', {
        outline: true,
        title: 'Listed in config while unavailable or dropped',
      }),
    );
  } else if (m.inConfig && !m.isDefault) {
    const cfgBadge = badge(doc, 'Config', 'neutral', {
      title: 'Configured in allowed/routing models',
    });
    cfgBadge.dataset['part'] = 'ep-badge-info';
    identTop.append(cfgBadge);
  }
  ident.append(identTop);

  const sub = el(doc, 'div', 'ep-sub');
  const subTip: string[] = [];
  if (row.fallbackTarget) {
    const fb = el(doc, 'span', 'ep-fallback', `→ ${row.fallbackTarget}`);
    sub.append(fb);
    subTip.push(`Rewrites to ${row.fallbackTarget}`);
    if (row.reasonText) {
      sub.append(el(doc, 'span', 'ep-reason', row.reasonText));
      subTip.push(row.reasonText);
    }
  } else if (row.reasonText) {
    sub.append(el(doc, 'span', 'ep-reason', row.reasonText));
    subTip.push(row.reasonText);
  } else {
    const metaBits: string[] = [];
    if (m.displayName && m.displayName.toLowerCase() !== m.id.toLowerCase()) {
      metaBits.push(m.displayName);
    }
    const extraAliases = m.aliases.filter((a) => a !== m.id);
    if (extraAliases.length > 0) {
      metaBits.push(
        `alias ${extraAliases.slice(0, 2).join(', ')}${extraAliases.length > 2 ? ` +${extraAliases.length - 2}` : ''}`,
      );
      subTip.push(`Aliases: ${extraAliases.join(', ')}`);
    }
    if (row.endpointText) metaBits.push(row.endpointText);
    if (metaBits.length > 0) {
      sub.append(el(doc, 'span', 'ep-sub-text', metaBits.join(' · ')));
      subTip.push(metaBits.join(' · '));
    }
    if (row.droppedFrom.length > 0) {
      const hint = el(
        doc,
        'span',
        'ep-dropped-from',
        `← ${formatNumber(row.droppedFrom.length)} dropped`,
      );
      hint.title = `Fallback target for: ${row.droppedFrom.join(', ')}`;
      sub.append(hint);
    }
  }
  if (sub.childNodes.length > 0) {
    if (subTip.length > 0) sub.title = subTip.join(' · ');
    ident.append(sub);
  }

  // 2. Backend surface & tier.
  const backend = el(doc, 'div', 'ep-backend');
  const surfEl = el(doc, 'span', 'ep-main', row.surfaceText);
  surfEl.title = row.surfaceText;
  backend.append(surfEl);
  if (row.tierText) {
    const tierEl = el(doc, 'span', 'ep-meta', row.tierText);
    backend.append(tierEl);
  }

  // 3. Availability / health status.
  const statusCell = el(doc, 'div', 'ep-status');
  statusCell.append(
    badge(doc, row.status.label, row.status.tone, {
      dot: row.status.dot,
      ...(row.reasonText ? {title: row.reasonText} : {}),
    }),
  );
  if (row.windowExpired) {
    const st = el(doc, 'span', 'ep-stale', 'Reset passed');
    st.dataset['tone'] = 'warn';
    statusCell.append(st);
  } else if (row.isStale) {
    const st = el(doc, 'span', 'ep-stale', 'Stale');
    st.dataset['tone'] = 'warn';
    if (row.freshnessText) st.title = row.freshnessText;
    statusCell.append(st);
  }

  // 4. Quota headroom & pool/reset/freshness.
  const headroom = el(doc, 'div', 'ep-headroom');
  const hrTop = el(doc, 'div', 'ep-headroom-top');
  if (row.headroomPct !== null) {
    const meter = doc.createElement('imp-meter') as ImpMeter;
    meter.min = 0;
    meter.max = 100;
    meter.value = Math.min(100, Math.max(0, row.headroomPct));
    if (row.headroomMode === 'usage5m') {
      meter.warnAt = USAGE_5M_WARN_PCT;
      meter.dangerAt = USAGE_5M_DANGER_PCT;
      meter.label = `${m.id} 5m usage`;
    } else {
      meter.tone =
        row.headroomTone === 'danger'
          ? 'danger'
          : row.headroomTone === 'warn'
            ? 'warn'
            : 'ok';
      meter.label = `${m.id} headroom`;
    }
    meter.setAttribute('data-part', 'row-meter');
    hrTop.append(meter);
  }
  const hrNum = el(doc, 'span', 'cell-num', row.headroomText);
  if (row.headroomText === MISSING_VALUE || row.headroomMode === 'unmetered') {
    hrNum.setAttribute('data-muted', '');
  } else if (row.headroomTone === 'warn' || row.headroomTone === 'danger') {
    hrNum.dataset['tone'] = row.headroomTone;
  }
  hrTop.append(hrNum);
  headroom.append(hrTop);

  const poolBits: string[] = [];
  if (row.poolLabel) poolBits.push(row.poolLabel);
  if (row.resetText) poolBits.push(`rst ${row.resetText}`);
  if (row.freshnessText) poolBits.push(row.freshnessText);
  if (poolBits.length > 0) {
    const poolEl = el(doc, 'span', 'ep-meta', poolBits.join(' · '));
    poolEl.title = poolBits.join(' · ');
    headroom.append(poolEl);
  }

  // 5. Context window & active usage / rate / cost.
  const rate = el(doc, 'div', 'ep-rate');
  const hasRateInfo =
    row.contextText !== MISSING_VALUE ||
    row.rateText.length > 0 ||
    row.throttleText !== null;
  if (!hasRateInfo) rate.setAttribute('data-empty', '');
  const ctxEl = el(doc, 'span', 'ep-main', row.contextText);
  if (row.contextText === MISSING_VALUE) ctxEl.setAttribute('data-muted', '');
  else ctxEl.title = row.contextText;
  rate.append(ctxEl);
  if (row.rateText || row.throttleText) {
    const rateMeta = el(doc, 'span', 'ep-meta');
    if (row.rateText) {
      rateMeta.append(doc.createTextNode(row.rateText));
      rateMeta.title = row.throttleText
        ? `${row.rateText} · ${row.throttleText}`
        : row.rateText;
    }
    if (row.throttleText) {
      if (row.rateText) rateMeta.append(doc.createTextNode(' · '));
      const thr = el(doc, 'span', 'ep-throttle', row.throttleText);
      thr.dataset['tone'] = 'warn';
      rateMeta.append(thr);
    }
    rate.append(rateMeta);
  }

  // 6. Actions (Set default + inspect pool/model drawer).
  const actions = el(doc, 'div', 'ep-actions');
  if (m.healthy && !m.isDefault && !opts.readOnly) {
    const setBtn = doc.createElement('imp-button') as ImpButton;
    setBtn.variant = 'ghost';
    setBtn.size = 'sm';
    setBtn.setAttribute('data-part', 'row-set-default');
    setBtn.dataset['modelId'] = m.id;
    if (row.bucket) setBtn.setAttribute('data-desktop-only', '');
    setBtn.textContent = 'Set default';
    const off = opts.offline === true;
    setBtn.disabled = off;
    if (off) setBtn.title = 'Unavailable offline';
    setBtn.setAttribute(
      'aria-label',
      off ? `Set ${m.displayName} as default model (Unavailable offline)` : `Set ${m.displayName} as default model`,
    );
    setBtn.addEventListener('imp-action', (ev) => {
      ev.stopPropagation();
      if (off) return;
      opts.onSetDefaultModel(m.id);
    });
    actions.append(setBtn);
  }
  if (row.bucket) {
    const insBtn = doc.createElement('imp-button') as ImpButton;
    insBtn.variant = 'ghost';
    insBtn.size = 'sm';
    insBtn.iconOnly = true;
    insBtn.setAttribute('data-part', 'inspect-btn');
    insBtn.dataset['bucketKey'] = row.bucket.bucketKey;
    insBtn.dataset['modelId'] = m.id;
    insBtn.setAttribute('aria-label', `Inspect ${m.displayName}`);
    insBtn.title = `Inspect ${m.displayName}`;
    const ico = doc.createElement('imp-icon');
    ico.setAttribute('name', 'info');
    ico.setAttribute('size', 'sm');
    insBtn.append(ico);
    const bk = row.bucket.bucketKey;
    insBtn.addEventListener('imp-action', (ev) => {
      ev.stopPropagation();
      opts.onInspectModel(bk, m.id, insBtn);
    });
    actions.append(insBtn);
  }

  card.append(ident, backend, statusCell, headroom, rate, actions);
  return card;
}

/** Renders the provider-grouped model endpoints panel (summary line + collapsible provider sections). */
export function renderModelEndpointsPanel(
  doc: Document,
  opts: RenderModelEndpointsOptions,
): HTMLElement {
  const wrap = el(doc, 'div', 'models-endpoints-panel');
  const {summary, rows} = opts;

  const sumBar = el(doc, 'div', 'ep-summary');
  const sumParts: string[] = [`${formatNumber(summary.usable)} usable`];
  if (summary.configured > 0) {
    sumParts.push(`${formatNumber(summary.configured)} configured`);
  }
  if (summary.dropped > 0) {
    sumParts.push(`${formatNumber(summary.dropped)} dropped`);
  }
  const otherExcl = Math.max(0, summary.excluded - summary.droppedExcluded);
  if (otherExcl > 0) sumParts.push(`${formatNumber(otherExcl)} excluded`);
  if (summary.freshnessText) {
    sumParts.push(
      summary.hasStale && !/stale/i.test(summary.freshnessText)
        ? `Stale · ${summary.freshnessText}`
        : summary.freshnessText,
    );
  }
  sumBar.append(el(doc, 'span', 'ep-summary-text', sumParts.join(' · ')));

  if (summary.unavailableInConfig > 0) {
    const chip = el(
      doc,
      'button',
      'ep-audit-chip',
      `${formatNumber(summary.unavailableInConfig)} unavailable in config`,
    );
    chip.type = 'button';
    chip.title =
      'Filter to configured models that are dropped, retiring, or unavailable';
    chip.addEventListener('click', () => opts.onShowUnavailableInConfig());
    sumBar.append(chip);
  }
  wrap.append(sumBar);

  if (rows.length === 0) return wrap;

  const grouped = new Map<string, ModelEndpointRow[]>();
  for (const r of rows) {
    let list = grouped.get(r.model.provider);
    if (!list) grouped.set(r.model.provider, (list = []));
    list.push(r);
  }
  const provTotals = new Map(summary.providers.map((p) => [p.id, p]));
  const orderedProviders = summary.providers
    .map((p) => p.id)
    .filter((id) => grouped.has(id));

  for (const provId of orderedProviders) {
    const list = grouped.get(provId)!;
    const totals = provTotals.get(provId);
    const collapsed = opts.collapsedProviders.has(provId);
    const sec = el(doc, 'section', 'ep-group');
    sec.dataset['provider'] = provId;

    const head = el(doc, 'button', 'ep-group-head');
    head.type = 'button';
    head.dataset['provider'] = provId;
    head.setAttribute('aria-expanded', collapsed ? 'false' : 'true');
    const chev = doc.createElement('imp-icon');
    chev.setAttribute('name', collapsed ? 'chevron-right' : 'chevron-down');
    chev.setAttribute('size', 'sm');
    const title = el(doc, 'span', 'ep-group-title', provId);
    const countLabel =
      totals && list.length < totals.total
        ? `${formatNumber(list.length)} / ${formatNumber(totals.total)}`
        : formatNumber(list.length);
    const cnt = el(doc, 'span', 'ep-group-count', countLabel);
    const surfSet = new Set<string>();
    for (const r of list) {
      if (r.model.surface && r.model.surface !== provId) {
        surfSet.add(r.model.surface);
      }
    }
    head.append(chev, title, cnt);
    if (surfSet.size > 0) {
      const surfHint = el(
        doc,
        'span',
        'ep-group-meta',
        [...surfSet].slice(0, 3).join(' · '),
      );
      head.append(surfHint);
    }
    head.addEventListener('click', () => opts.onToggleProvider(provId));
    sec.append(head);

    if (!collapsed) {
      const cols = el(doc, 'div', 'ep-cols');
      cols.setAttribute('aria-hidden', 'true');
      for (const lbl of [
        'Model / Endpoint',
        'Backend / Tier',
        'Status',
        'Headroom / Pool',
        'Context / Rate',
        '',
      ]) {
        cols.append(el(doc, 'span', 'ep-col-th', lbl));
      }
      sec.append(cols);

      const body = el(doc, 'div', 'ep-list');
      for (const r of list) {
        body.append(renderEndpointRow(doc, r, opts));
      }
      sec.append(body);
    }
    wrap.append(sec);
  }

  return wrap;
}
