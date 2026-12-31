// Lazy-loaded vendor-neutral ProviderQuotaReport v1 parser, projector, and renderer.
// Dynamically imported by quota.ts only when a snapshot carries `meta.provider_quota` so the
// `models` plugin static entry closure stays under its perf-ratchet ceiling.

import type { ImpBadge } from '@imp/components/badge';
import type { ImpButton } from '@imp/components/button';
import type { ImpMeter } from '@imp/components/meter';
import type { PageSearchItem } from '@imp/components/omnibox_search';
import type { ImpPlot } from '@imp/components/plot';
import type { ImpTabs, TabsChangeDetail } from '@imp/components/tabs';
import type { MountedWidget, WidgetRegistry } from '@imp/core/widgets';
import {
  MISSING_VALUE,
  formatDate,
  formatNumber,
  formatPercent,
  formatRate,
  formatSI,
} from '@imp/core/format';
import {
  SLOT_PLOT_DIM_KEYS,
  SLOT_PLOT_DIM_META,
  UNTRACKED_429_HINT,
  buildQuotaPlotSpec,
  evaluateSlotMetrics,
  formatAgeText,
  formatShortDuration,
  hasSharedSlotDefault,
  isLegacyQuotaTab,
  isRecord,
  isSafeRecordKey,
  normalizeQuotaTabId,
  quotaDomEl,
  resolveSlotCapacity,
  sanitizeHttpUrl,
  summarizeGuardrailEnforcement,
} from './quota_model.js';
import type {
  ProjectedBucket,
  ProjectedMetric5m,
  ProjectedModel,
  QuotaDrawerRenderHost,
  QuotaSnapshot,
  QuotaTabPluginHost,
  QuotaWindowId,
  QuotaWindowKey,
  SlotPlotDimKey,
} from './quota_model.js';

const frz = Object.freeze;

// ── Vendor-neutral ProviderQuotaReport v1 (QuotaProfile.meta.provider_quota) ────────────────────

export type ProviderQuotaStatus =
  | 'ok'
  | 'unsupported'
  | 'unavailable'
  | 'rate_limited'
  | 'auth_required'
  | 'error';

export type ProviderQuotaBucketKind =
  | 'percent_used'
  | 'percent_remaining'
  | 'rate_limit'
  | 'credits'
  | 'units'
  | 'unmetered'
  | 'info';

export type ProviderQuotaTone = 'neutral' | 'ok' | 'warn' | 'danger';

export interface ProviderQuotaBucket {
  readonly id: string;
  readonly group: string | null;
  readonly label: string;
  readonly windowLabel: string | null;
  readonly windowMs: number | null;
  readonly kind: ProviderQuotaBucketKind;
  readonly quotedValue: string;
  readonly quotedDetail: string | null;
  readonly value: number | null;
  readonly limit: number | null;
  readonly unit: string | null;
  readonly usedFraction: number | null;
  readonly meterFraction: number | null;
  readonly resetAtMs: number | null;
  readonly resetLabel: string | null;
  readonly disabled: boolean;
  readonly isLocalUsage: boolean;
}

export interface ProviderQuotaReport {
  readonly schemaVersion: number;
  readonly providerId: string;
  readonly displayName: string;
  readonly sortOrder: number | null;
  readonly planLabel: string | null;
  readonly authLabel: string | null;
  readonly sourceLabel: string | null;
  readonly sourceUrl: string | null;
  readonly status: ProviderQuotaStatus;
  readonly statusMessage: string | null;
  readonly asOfMs: number | null;
  readonly checkedAtMs: number;
  readonly buckets: readonly ProviderQuotaBucket[];
}

export interface ProjectedProviderQuotaBucket extends ProviderQuotaBucket {
  readonly tone: ProviderQuotaTone;
  readonly fillFraction: number | null;
  readonly resetText: string;
  readonly resetTitle: string;
  readonly windowExpired: boolean;
}

export interface ProjectedProviderQuotaGroup {
  readonly label: string | null;
  readonly buckets: readonly ProjectedProviderQuotaBucket[];
}

export interface ProjectedProviderQuotaCard {
  readonly providerId: string;
  readonly displayName: string;
  readonly sortOrder: number;
  readonly planLabel: string | null;
  readonly authLabel: string | null;
  readonly sourceLabel: string | null;
  readonly sourceUrl: string | null;
  readonly status: ProviderQuotaStatus;
  readonly statusMessage: string | null;
  readonly asOfMs: number | null;
  readonly checkedAtMs: number;
  readonly isStale: boolean;
  readonly alertTone: 'none' | 'warn' | 'danger';
  readonly badgeText: string | null;
  readonly badgeTone: 'neutral' | 'warn' | 'danger';
  readonly freshnessText: string;
  readonly freshnessTitle: string;
  readonly bucketKeys: readonly string[];
  readonly buckets: readonly ProjectedProviderQuotaBucket[];
  readonly groups: readonly ProjectedProviderQuotaGroup[];
  readonly tabId: string | null;
  readonly tabLabel: string | null;
  readonly tabSortOrder: number | null;
  readonly tabWidget: string | null;
}

export type QuotaProviderTabKind = 'provider' | 'shared-slot' | 'widget';

/** Descriptor for one provider-owned tab page on the Quota view (zero closed provider enum). */
export interface ProjectedQuotaProviderTab {
  readonly id: string;
  readonly label: string;
  readonly sortOrder: number;
  readonly kind: QuotaProviderTabKind;
  readonly widgetKind: string | null;
  readonly bucketKeys: readonly string[];
  readonly slotBucketKeys: readonly string[];
  readonly dialSources: readonly string[];
  readonly card: ProjectedProviderQuotaCard | null;
}

export interface QuotaTabMetaParsed {
  readonly id: string;
  readonly label: string;
  readonly sortOrder: number | null;
  readonly widget: string | null;
}

export const QUOTA_TAB_WIDGET_SLOT_PREFIX = 'models.quota.tab' as const;
const QUOTA_WIDGET_KIND_RE = /^[a-z][a-z0-9_-]{0,31}\.[a-z][a-z0-9_-]{0,47}$/;
const QUOTA_RESERVED_WIDGETS = new Set(['models.quota', 'models.quota_pill', 'models.quota_detail']);

function parseSafeWidgetKind(raw: unknown): string | null {
  const s = pqCleanText(raw);
  if (!s || !QUOTA_WIDGET_KIND_RE.test(s) || QUOTA_RESERVED_WIDGETS.has(s)) return null;
  const dot = s.indexOf('.');
  return isSafeRecordKey(s.slice(0, dot)) && isSafeRecordKey(s.slice(dot + 1)) ? s : null;
}

function widgetPluginOf(kind: string): string {
  const dot = kind.indexOf('.');
  return dot > 0 ? kind.slice(0, dot) : '';
}

function readDisabledPlugins(host?: QuotaTabPluginHost | null): ReadonlySet<string> {
  const raw = host?.disabledPlugins;
  if (!raw) return EMPTY_STR_SET;
  if (raw instanceof Set) return raw;
  const list = 'peek' in raw ? raw.peek() : Array.isArray(raw) ? raw : null;
  if (!Array.isArray(list) || list.length === 0) return EMPTY_STR_SET;
  return new Set(list.filter((v): v is string => typeof v === 'string' && v.length > 0));
}

const EMPTY_STR_SET: ReadonlySet<string> = new Set();

function isWidgetPluginDisabled(kind: string, disabled: ReadonlySet<string>): boolean {
  if (disabled.size === 0) return false;
  const plugin = widgetPluginOf(kind);
  return !plugin || disabled.has(plugin) || disabled.has(plugin.toLowerCase());
}

function cardTabId(card: ProjectedProviderQuotaCard): string {
  return card.tabId ?? normalizeQuotaTabId(card.providerId);
}

/** Parses and validates `QuotaProfile.meta.quota_tab` (`{ id, label, sort_order?, widget? }`). */
export function parseQuotaTabMeta(raw: unknown): QuotaTabMetaParsed | null {
  if (!isRecord(raw)) return null;
  const id = normalizeQuotaTabId(raw['id']);
  if (!id) return null;
  const label = pqCleanText(raw['label']) || id;
  const rawSort = raw['sort_order'];
  const sortOrder =
    typeof rawSort === 'number' && Number.isFinite(rawSort) && rawSort >= 0
      ? Math.trunc(rawSort)
      : null;
  return frz({
    id,
    label,
    sortOrder,
    widget: parseSafeWidgetKind(raw['widget']),
  });
}

export interface ProviderQuotaPanelSignature {
  readonly sig: string;
  readonly freshness: ReadonlyMap<string, { readonly text: string; readonly title: string }>;
  readonly resets: ReadonlyMap<string, { readonly text: string; readonly title: string }>;
}

const PQ_WARN_USED = 0.75;
const PQ_DANGER_USED = 0.9;
const PQ_DEFAULT_SORT = 1_000;
const PQ_STATUSES = new Set<string>([
  'ok',
  'unsupported',
  'unavailable',
  'rate_limited',
  'auth_required',
  'error',
]);
const PQ_KINDS = new Set<string>([
  'percent_used',
  'percent_remaining',
  'rate_limit',
  'credits',
  'units',
  'unmetered',
  'info',
]);
const PQ_STATUS_RANK: Readonly<Record<ProviderQuotaStatus, number>> = frz({
  error: 0,
  auth_required: 1,
  rate_limited: 2,
  unavailable: 3,
  ok: 4,
  unsupported: 5,
});

function pqCleanText(raw: unknown): string {
  if (typeof raw !== 'string') return '';
  let out = '';
  for (let i = 0; i < raw.length; i++) {
    const c = raw.charCodeAt(i);
    out += c <= 0x1f || c === 0x7f ? ' ' : raw[i]!;
  }
  return out.trim();
}

function pqOptText(raw: unknown): string | null {
  const s = pqCleanText(raw);
  return s ? s : null;
}

function pqNonNeg(raw: unknown): number | null {
  return typeof raw === 'number' && Number.isFinite(raw) && raw >= 0 ? raw : null;
}

function pqPos(raw: unknown): number | null {
  return typeof raw === 'number' && Number.isFinite(raw) && raw > 0 ? raw : null;
}

function pqUnit(raw: unknown): number | null {
  return typeof raw === 'number' && Number.isFinite(raw) ? Math.min(1, Math.max(0, raw)) : null;
}

/** Single shared threshold-to-tone mapping over normalized `used_fraction` (`0..=1`). */
export function providerQuotaTone(usedFraction: number | null): ProviderQuotaTone {
  if (usedFraction === null || !Number.isFinite(usedFraction)) return 'neutral';
  if (usedFraction >= PQ_DANGER_USED) return 'danger';
  if (usedFraction >= PQ_WARN_USED) return 'warn';
  return 'ok';
}

function parseProviderQuotaBucket(raw: unknown): ProviderQuotaBucket | null {
  if (!isRecord(raw)) return null;
  const id = pqCleanText(raw['id']);
  const quotedValue = pqCleanText(raw['quoted_value']);
  if (!id || !quotedValue) return null;
  const kindRaw = pqCleanText(raw['kind']).toLowerCase();
  const kind: ProviderQuotaBucketKind = PQ_KINDS.has(kindRaw)
    ? (kindRaw as ProviderQuotaBucketKind)
    : 'info';
  const disabled = raw['disabled'] === true;
  const noBar = disabled || kind === 'unmetered' || kind === 'info';
  return frz({
    id,
    group: pqOptText(raw['group']),
    label: pqCleanText(raw['label']) || id,
    windowLabel: pqOptText(raw['window_label']),
    windowMs: pqPos(raw['window_ms']),
    kind,
    quotedValue,
    quotedDetail: pqOptText(raw['quoted_detail']),
    value: pqNonNeg(raw['value']),
    limit: pqNonNeg(raw['limit']),
    unit: pqOptText(raw['unit']),
    usedFraction: noBar ? null : pqUnit(raw['used_fraction']),
    meterFraction: noBar ? null : pqUnit(raw['meter_fraction']),
    resetAtMs: pqPos(raw['reset_at_ms']),
    resetLabel: pqOptText(raw['reset_label']),
    disabled,
    isLocalUsage: raw['is_local_usage'] === true,
  });
}

/** Parses and sanitizes `QuotaProfile.meta.provider_quota` (v1) with zero closed provider enum. */
export function parseProviderQuotaReport(
  raw: unknown,
  fallbackProvider = '',
  fallbackDisplayName = '',
): ProviderQuotaReport | null {
  if (!isRecord(raw)) return null;
  const providerId = pqCleanText(raw['provider_id']) || pqCleanText(fallbackProvider);
  if (!providerId) return null;
  const displayName =
    pqCleanText(raw['display_name']) || pqCleanText(fallbackDisplayName) || providerId;
  const statusRaw = pqCleanText(raw['status']).toLowerCase();
  const status: ProviderQuotaStatus = PQ_STATUSES.has(statusRaw)
    ? (statusRaw as ProviderQuotaStatus)
    : 'ok';
  const rawVer = raw['schema_version'];
  const schemaVersion =
    typeof rawVer === 'number' && Number.isInteger(rawVer) && rawVer > 0 ? rawVer : 1;
  const rawSort = raw['sort_order'];
  const sortOrder =
    typeof rawSort === 'number' && Number.isFinite(rawSort) && rawSort >= 0
      ? Math.trunc(rawSort)
      : null;
  const buckets: ProviderQuotaBucket[] = [];
  if (Array.isArray(raw['buckets'])) {
    for (const item of raw['buckets']) {
      const parsed = parseProviderQuotaBucket(item);
      if (parsed) buckets.push(parsed);
    }
  }
  const checkedAtMs = pqNonNeg(raw['checked_at_ms']) ?? 0;
  return frz({
    schemaVersion,
    providerId,
    displayName,
    sortOrder,
    planLabel: pqOptText(raw['plan_label']),
    authLabel: pqOptText(raw['auth_label']),
    sourceLabel: pqOptText(raw['source_label']),
    sourceUrl: sanitizeHttpUrl(raw['source_url']),
    status,
    statusMessage: pqOptText(raw['status_message']),
    asOfMs: pqPos(raw['as_of_ms']),
    checkedAtMs,
    buckets: frz(buckets),
  });
}

function pqBucketsFromConstraints(b: ProjectedBucket): ProviderQuotaBucket[] {
  const out: ProviderQuotaBucket[] = [];
  for (const row of b.constraintRows) {
    const kind: ProviderQuotaBucketKind =
      row.kind === 'rate_limit'
        ? 'rate_limit'
        : row.kind === 'credit_balance'
          ? 'credits'
          : row.kind === 'unmetered'
            ? 'unmetered'
            : row.kind === 'rolling_budget'
              ? 'percent_remaining'
              : 'units';
    const noBar = kind === 'unmetered';
    const rem = noBar ? null : pqUnit(row.remainingFraction);
    const used = rem !== null ? Math.min(1, Math.max(0, 1 - rem)) : null;
    const quoted = pqCleanText(row.primaryText) || MISSING_VALUE;
    out.push(
      frz({
        id: `${b.bucketId || b.bucketKey}:${row.id}`,
        group: null,
        label: pqCleanText(row.label) || b.displayName || row.id,
        windowLabel: pqOptText(row.windowLabel),
        windowMs: null,
        kind,
        quotedValue: quoted,
        quotedDetail: pqOptText(row.secondaryText),
        value: pqNonNeg(row.remainingUnits),
        limit: pqNonNeg(row.limitUnits),
        unit: pqOptText(row.unit),
        usedFraction: used,
        meterFraction: rem,
        resetAtMs: pqPos(row.resetAtMs),
        resetLabel: null,
        disabled: false,
        isLocalUsage: false,
      }),
    );
  }
  return out;
}

function pqFormatReset(
  resetAtMs: number | null,
  resetLabel: string | null,
  nowMs: number,
): { readonly text: string; readonly title: string; readonly expired: boolean } {
  if (resetAtMs !== null && resetAtMs > 0) {
    const exact = formatDate(resetAtMs, { style: 'medium' });
    const iso = formatDate(resetAtMs, { style: 'iso' });
    const title = `Resets ${exact} (${iso})`;
    const rem = resetAtMs - nowMs;
    if (rem <= 0) {
      return { text: 'Reset elapsed · refresh to update', title, expired: true };
    }
    return { text: `Resets in ${formatShortDuration(rem)} · ${exact}`, title, expired: false };
  }
  if (resetLabel) {
    return { text: `Resets ${resetLabel}`, title: `Resets ${resetLabel}`, expired: false };
  }
  return { text: '', title: '', expired: false };
}

function pqFormatFreshness(
  asOfMs: number | null,
  checkedAtMs: number,
  nowMs: number,
): { readonly text: string; readonly title: string } {
  const tips: string[] = [];
  if (asOfMs !== null && asOfMs > 0) {
    tips.push(`Data as of ${formatDate(asOfMs, { style: 'medium' })} (${formatDate(asOfMs, { style: 'iso' })})`);
  }
  if (checkedAtMs > 0) {
    tips.push(`Checked ${formatDate(checkedAtMs, { style: 'medium' })} (${formatDate(checkedAtMs, { style: 'iso' })})`);
  }
  const title = tips.join(' · ');
  const checkedAge =
    checkedAtMs > 0 ? formatAgeText(Math.max(0, nowMs - checkedAtMs), nowMs, checkedAtMs) : '';
  const asOfAge =
    asOfMs !== null && asOfMs > 0 ? formatAgeText(Math.max(0, nowMs - asOfMs), nowMs, asOfMs) : '';
  const lower = (s: string): string => (s === 'Just now' ? 'just now' : s);
  if (asOfMs !== null && asOfMs > 0 && checkedAtMs > 0 && Math.abs(checkedAtMs - asOfMs) >= 60_000) {
    return { text: `Data as of ${lower(asOfAge)} · Checked ${lower(checkedAge)}`, title };
  }
  if (checkedAge) return { text: `Checked ${lower(checkedAge)}`, title };
  if (asOfAge) return { text: `Data as of ${lower(asOfAge)}`, title };
  return { text: 'Not checked yet', title };
}

function pqStatusBadge(
  status: ProviderQuotaStatus,
  isStale: boolean,
): { readonly text: string | null; readonly tone: 'neutral' | 'warn' | 'danger' } {
  switch (status) {
    case 'rate_limited':
      return { text: 'Rate limited', tone: 'warn' };
    case 'auth_required':
      return { text: 'Auth required', tone: 'warn' };
    case 'error':
      return { text: 'Error', tone: 'danger' };
    case 'unavailable':
      return { text: 'Unavailable', tone: 'neutral' };
    case 'unsupported':
      return { text: 'No quota API', tone: 'neutral' };
    case 'ok':
      return isStale ? { text: 'Stale', tone: 'warn' } : { text: null, tone: 'neutral' };
  }
}

/**
 * Groups visible, enabled, non-slot `QuotaProfile`s carrying `meta.provider_quota` into
 * provider-native cards keyed by open `provider_id`.
 */
export function projectProviderQuotaCards(
  snapshot: QuotaSnapshot,
): readonly ProjectedProviderQuotaCard[] {
  const nowMs = snapshot.nowMs;
  const grouped = new Map<string, Array<{ readonly bucket: ProjectedBucket; readonly report: ProviderQuotaReport }>>();
  for (const b of snapshot.visibleBuckets) {
    if (b.hidden || !b.providerEnabled || b.scopeCategory === 'shared-slot') continue;
    const report = parseProviderQuotaReport(b.meta.providerQuota, b.provider, b.displayName);
    if (!report) continue;
    const list = grouped.get(report.providerId);
    if (list) list.push({ bucket: b, report });
    else grouped.set(report.providerId, [{ bucket: b, report }]);
  }
  if (grouped.size === 0) return frz([]);

  const cards: ProjectedProviderQuotaCard[] = [];
  for (const [providerId, entries] of grouped) {
    entries.sort((a, b) => b.bucket.updatedMs - a.bucket.updatedMs);
    const primary = entries[0]!;
    let sortOrder = PQ_DEFAULT_SORT;
    let planLabel: string | null = null;
    let authLabel: string | null = null;
    let sourceLabel: string | null = null;
    let sourceUrl: string | null = null;
    let status: ProviderQuotaStatus = primary.report.status;
    let statusMessage: string | null = primary.report.statusMessage;
    let asOfMs: number | null = null;
    let checkedAtMs = 0;
    let staleAfterMs = primary.bucket.staleAfterMs;
    let tabId: string | null = null;
    let tabLabel: string | null = null;
    let tabSortOrder: number | null = null;
    let tabWidget: string | null = null;
    const bucketKeys: string[] = [];
    const byBucketId = new Map<string, ProviderQuotaBucket>();

    for (const { bucket, report } of entries) {
      bucketKeys.push(bucket.bucketKey);
      const qtm = parseQuotaTabMeta(bucket.meta.quotaTab);
      if (qtm) {
        tabId ??= qtm.id;
        tabLabel ??= qtm.label;
        if (qtm.sortOrder !== null && (tabSortOrder === null || qtm.sortOrder < tabSortOrder)) {
          tabSortOrder = qtm.sortOrder;
        }
        tabWidget ??= qtm.widget;
      }
      if (report.sortOrder !== null && report.sortOrder < sortOrder) sortOrder = report.sortOrder;
      planLabel ??= report.planLabel;
      authLabel ??= report.authLabel;
      sourceLabel ??= report.sourceLabel;
      sourceUrl ??= report.sourceUrl;
      if (PQ_STATUS_RANK[report.status] < PQ_STATUS_RANK[status]) {
        status = report.status;
        if (report.statusMessage) statusMessage = report.statusMessage;
      } else if (!statusMessage && report.statusMessage) {
        statusMessage = report.statusMessage;
      }
      if (report.asOfMs !== null && (asOfMs === null || report.asOfMs > asOfMs)) {
        asOfMs = report.asOfMs;
      }
      const effChecked = report.checkedAtMs > 0 ? report.checkedAtMs : bucket.updatedMs;
      if (effChecked > checkedAtMs) checkedAtMs = effChecked;
      if (bucket.staleAfterMs > 0 && bucket.staleAfterMs < staleAfterMs) {
        staleAfterMs = bucket.staleAfterMs;
      }
      const rawBuckets =
        report.buckets.length > 0
          ? report.buckets
          : report.status === 'ok'
            ? pqBucketsFromConstraints(bucket)
            : [];
      for (const rb of rawBuckets) {
        if (!byBucketId.has(rb.id)) byBucketId.set(rb.id, rb);
      }
    }

    let alertTone: 'none' | 'warn' | 'danger' = 'none';
    const projectedBuckets: ProjectedProviderQuotaBucket[] = [];
    const groupMap = new Map<string, { label: string | null; items: ProjectedProviderQuotaBucket[] }>();
    for (const rb of byBucketId.values()) {
      const noBar = rb.disabled || rb.kind === 'unmetered' || rb.kind === 'info';
      const tone = noBar || rb.isLocalUsage ? 'neutral' : providerQuotaTone(rb.usedFraction);
      if (tone === 'danger') alertTone = 'danger';
      else if (tone === 'warn' && alertTone === 'none') alertTone = 'warn';
      const fillFraction = noBar
        ? null
        : rb.meterFraction !== null
          ? rb.meterFraction
          : rb.usedFraction !== null
            ? rb.kind === 'percent_remaining'
              ? Math.min(1, Math.max(0, 1 - rb.usedFraction))
              : rb.usedFraction
            : null;
      const rst = pqFormatReset(rb.resetAtMs, rb.resetLabel, nowMs);
      const pb: ProjectedProviderQuotaBucket = frz({
        ...rb,
        tone,
        fillFraction,
        resetText: rst.text,
        resetTitle: rst.title,
        windowExpired: rst.expired,
      });
      projectedBuckets.push(pb);
      const gk = rb.group ?? '';
      let g = groupMap.get(gk);
      if (!g) {
        g = { label: rb.group, items: [] };
        groupMap.set(gk, g);
      }
      g.items.push(pb);
    }

    const sampleTs = asOfMs ?? (status === 'ok' && checkedAtMs > 0 ? checkedAtMs : null);
    const isStale =
      sampleTs !== null && staleAfterMs > 0 && nowMs - sampleTs > staleAfterMs;
    const badge = pqStatusBadge(status, isStale);
    const freshness = pqFormatFreshness(asOfMs, checkedAtMs, nowMs);
    const groups = [...groupMap.values()].map((g) =>
      frz({ label: g.label, buckets: frz(g.items) }),
    );
    cards.push(
      frz({
        providerId,
        displayName: primary.report.displayName,
        sortOrder,
        planLabel,
        authLabel,
        sourceLabel,
        sourceUrl,
        status,
        statusMessage,
        asOfMs,
        checkedAtMs,
        isStale,
        alertTone,
        badgeText: badge.text,
        badgeTone: badge.tone,
        freshnessText: freshness.text,
        freshnessTitle: freshness.title,
        bucketKeys: frz(bucketKeys),
        buckets: frz(projectedBuckets),
        groups: frz(groups),
        tabId,
        tabLabel,
        tabSortOrder,
        tabWidget,
      }),
    );
  }

  cards.sort(
    (a, b) =>
      a.sortOrder - b.sortOrder ||
      a.displayName.localeCompare(b.displayName) ||
      a.providerId.localeCompare(b.providerId),
  );
  return frz(cards);
}

/** Filters projected provider quota cards (and, when `narrowBuckets` is set, buckets/groups) by free text or `provider:` / `status:` tokens. */
export function filterProviderQuotaCards(
  cards: readonly ProjectedProviderQuotaCard[],
  rawQuery: string,
  opts?: { readonly narrowBuckets?: boolean },
): readonly ProjectedProviderQuotaCard[] {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return cards;
  const tokens = q.split(/\s+/).filter(Boolean);
  const out: ProjectedProviderQuotaCard[] = [];
  for (const card of cards) {
    const headHay = [
      card.providerId,
      card.displayName,
      card.tabId ?? '',
      card.tabLabel ?? '',
      card.planLabel ?? '',
      card.authLabel ?? '',
      card.status,
      card.badgeText ?? '',
      card.statusMessage ?? '',
    ]
      .join(' ')
      .toLowerCase();
    const bucketHay = (b: ProjectedProviderQuotaBucket): string =>
      [b.label, b.group ?? '', b.windowLabel ?? '', b.quotedValue, b.quotedDetail ?? '', b.unit ?? '']
        .join(' ')
        .toLowerCase();
    const freeTokens: string[] = [];
    let metaOk = true;
    for (const tok of tokens) {
      if (tok.startsWith('provider:')) {
        const want = tok.slice('provider:'.length);
        if (!card.providerId.toLowerCase().includes(want) && !card.displayName.toLowerCase().includes(want)) {
          metaOk = false;
          break;
        }
      } else if (tok.startsWith('status:')) {
        const want = tok.slice('status:'.length);
        if (!card.status.includes(want) && !(card.isStale && want === 'stale')) {
          metaOk = false;
          break;
        }
      } else {
        freeTokens.push(tok.startsWith('#') ? tok.slice(1) : tok);
      }
    }
    if (!metaOk) continue;
    const unmatchedByHead = freeTokens.filter((t) => t.length > 0 && !headHay.includes(t));
    if (unmatchedByHead.length === 0) {
      out.push(card);
      continue;
    }
    if (opts?.narrowBuckets) {
      const kept = card.buckets.filter((b) => {
        const bh = bucketHay(b);
        return unmatchedByHead.every((t) => bh.includes(t));
      });
      if (kept.length === 0) continue;
      if (kept.length === card.buckets.length) {
        out.push(card);
      } else {
        const keptSet = new Set(kept);
        const groups = card.groups
          .map((g) => frz({ label: g.label, buckets: frz(g.buckets.filter((b) => keptSet.has(b))) }))
          .filter((g) => g.buckets.length > 0);
        out.push(frz({ ...card, buckets: frz(kept), groups: frz(groups) }));
      }
    } else {
      const hay = `${headHay} ${card.buckets.map(bucketHay).join(' ')}`;
      if (unmatchedByHead.every((t) => hay.includes(t))) out.push(card);
    }
  }
  return frz(out);
}

/** Computes a structural signature (excluding ticking age/countdown text) for zero-churn updates. */
export function providerQuotaSignature(
  cards: readonly ProjectedProviderQuotaCard[],
): ProviderQuotaPanelSignature {
  const freshness = new Map<string, { readonly text: string; readonly title: string }>();
  const resets = new Map<string, { readonly text: string; readonly title: string }>();
  const parts: string[] = [];
  for (const c of cards) {
    freshness.set(c.providerId, { text: c.freshnessText, title: c.freshnessTitle });
    parts.push(
      [
        c.providerId,
        c.displayName,
        c.planLabel ?? '',
        c.authLabel ?? '',
        c.sourceLabel ?? '',
        c.sourceUrl ?? '',
        c.status,
        c.statusMessage ?? '',
        c.isStale ? '1' : '0',
        c.alertTone,
        c.badgeText ?? '',
        c.badgeTone,
      ].join('\x01'),
    );
    for (const b of c.buckets) {
      const rk = `${c.providerId}\x00${b.id}`;
      resets.set(rk, { text: b.resetText, title: b.resetTitle });
      parts.push(
        [
          b.id,
          b.group ?? '',
          b.label,
          b.windowLabel ?? '',
          b.kind,
          b.quotedValue,
          b.quotedDetail ?? '',
          b.tone,
          b.fillFraction === null ? '' : b.fillFraction.toFixed(4),
          b.resetText ? '1' : '0',
          b.windowExpired ? '1' : '0',
          b.disabled ? '1' : '0',
          b.isLocalUsage ? '1' : '0',
        ].join('\x01'),
      );
    }
  }
  return { sig: parts.join('\x02'), freshness, resets };
}

/** Patches ticking freshness and reset-countdown labels in place without rebuilding DOM nodes. */
export function patchProviderQuotaAges(
  root: HTMLElement,
  meta: ProviderQuotaPanelSignature,
): void {
  for (const el of root.querySelectorAll<HTMLElement>('[data-part="provider-freshness"]')) {
    const pid = el.dataset['providerId'] ?? '';
    const next = meta.freshness.get(pid);
    if (!next) continue;
    if (el.textContent !== next.text) el.textContent = next.text;
    if (el.title !== next.title) el.title = next.title;
  }
  for (const el of root.querySelectorAll<HTMLElement>('[data-part="provider-bucket-reset"]')) {
    const pid = el.dataset['providerId'] ?? '';
    const bid = el.dataset['bucketId'] ?? '';
    const next = meta.resets.get(`${pid}\x00${bid}`);
    if (!next) continue;
    if (el.textContent !== next.text) el.textContent = next.text;
    if (el.title !== next.title) el.title = next.title;
  }
}

function pqMakeBadge(
  doc: Document,
  text: string,
  tone: string,
  part: string,
  variant?: string,
): ImpBadge {
  const b = doc.createElement('imp-badge') as ImpBadge;
  b.setAttribute('size', 'sm');
  b.setAttribute('tone', tone);
  if (variant) b.setAttribute('variant', variant);
  b.setAttribute('data-part', part);
  b.textContent = text;
  return b;
}

/** Renders the data-driven provider-native quota cards section (zero hardcoded provider names). */
export function renderProviderQuotaPanel(
  doc: Document,
  cards: readonly ProjectedProviderQuotaCard[],
  opts?: { readonly showHeading?: boolean },
): HTMLElement {
  const section = quotaDomEl(doc, 'section', 'provider-section');
  section.setAttribute('aria-label', 'Provider quotas');

  if (opts?.showHeading) {
    const head = quotaDomEl(doc, 'div', 'provider-section-head');
    const title = quotaDomEl(doc, 'h2', 'provider-section-title');
    title.textContent = 'Providers';
    const count = quotaDomEl(doc, 'span', 'provider-section-count');
    count.textContent = String(cards.length);
    head.append(title, count);
    section.append(head);
  }

  const grid = quotaDomEl(doc, 'div', 'provider-grid');
  if (cards.length === 1) grid.dataset['single'] = 'true';
  for (const card of cards) {
    const art = quotaDomEl(doc, 'article', 'provider-card');
    art.dataset['providerId'] = card.providerId;
    art.dataset['status'] = card.status;
    if (card.alertTone !== 'none') art.dataset['alert'] = card.alertTone;
    if (card.isStale) art.dataset['stale'] = 'true';
    art.tabIndex = -1;

    const head = quotaDomEl(doc, 'header', 'provider-head');
    const titleRow = quotaDomEl(doc, 'div', 'provider-title-row');
    const name = quotaDomEl(doc, 'h3', 'provider-name');
    name.textContent = card.displayName;
    titleRow.append(name);
    if (card.planLabel) {
      titleRow.append(pqMakeBadge(doc, card.planLabel, 'neutral', 'provider-plan', 'outline'));
    }
    if (card.badgeText) {
      titleRow.append(pqMakeBadge(doc, card.badgeText, card.badgeTone, 'provider-status'));
    }

    const metaRow = quotaDomEl(doc, 'div', 'provider-meta');
    if (card.authLabel) {
      const auth = quotaDomEl(doc, 'span', 'provider-auth');
      auth.textContent = card.authLabel;
      metaRow.append(auth);
    }
    const fresh = quotaDomEl(doc, 'span', 'provider-freshness');
    fresh.dataset['providerId'] = card.providerId;
    fresh.textContent = card.freshnessText;
    if (card.freshnessTitle) fresh.title = card.freshnessTitle;
    metaRow.append(fresh);
    head.append(titleRow, metaRow);
    art.append(head);

    if (card.statusMessage) {
      const note = quotaDomEl(doc, 'p', 'provider-note');
      note.dataset['tone'] =
        card.status === 'error'
          ? 'danger'
          : card.status === 'rate_limited' || card.status === 'auth_required'
            ? 'warn'
            : 'neutral';
      note.textContent = card.statusMessage;
      art.append(note);
    }

    if (card.groups.length > 0) {
      const body = quotaDomEl(doc, 'div', 'provider-groups');
      for (const grp of card.groups) {
        const gEl = quotaDomEl(doc, 'div', 'provider-group');
        if (grp.label) {
          const gTitle = quotaDomEl(doc, 'div', 'provider-group-label');
          gTitle.textContent = grp.label;
          gEl.append(gTitle);
        }
        const list = quotaDomEl(doc, 'div', 'provider-buckets');
        for (const b of grp.buckets) {
          const row = quotaDomEl(doc, 'div', 'provider-bucket');
          row.dataset['bucketId'] = b.id;
          row.dataset['kind'] = b.kind;
          row.dataset['tone'] = b.tone;
          if (b.disabled) row.dataset['disabled'] = 'true';

          const top = quotaDomEl(doc, 'div', 'provider-bucket-top');
          const lead = quotaDomEl(doc, 'div', 'provider-bucket-lead');
          const lbl = quotaDomEl(doc, 'span', 'provider-bucket-label');
          lbl.textContent = b.label;
          lead.append(lbl);
          if (b.windowLabel) {
            const win = quotaDomEl(doc, 'span', 'provider-bucket-window');
            win.textContent = b.windowLabel;
            lead.append(win);
          }
          if (b.isLocalUsage) {
            lead.append(pqMakeBadge(doc, 'Local usage', 'neutral', 'provider-local-badge', 'outline'));
          }

          const valWrap = quotaDomEl(doc, 'div', 'provider-bucket-values');
          const val = quotaDomEl(doc, 'span', 'provider-bucket-value');
          val.setAttribute('dir', 'auto');
          val.textContent = b.quotedValue;
          valWrap.append(val);
          if (b.quotedDetail) {
            const det = quotaDomEl(doc, 'span', 'provider-bucket-detail');
            det.setAttribute('dir', 'auto');
            det.textContent = b.quotedDetail;
            valWrap.append(det);
          }
          top.append(lead, valWrap);
          row.append(top);

          if (b.fillFraction !== null) {
            const meter = doc.createElement('imp-meter') as ImpMeter;
            meter.min = 0;
            meter.max = 100;
            meter.value = Math.min(100, Math.max(0, b.fillFraction * 100));
            meter.tone = b.tone;
            meter.label = `${card.displayName} ${b.label}`;
            meter.setAttribute('data-part', 'provider-meter');
            meter.setAttribute('format', 'percent');
            meter.setAttribute('aria-valuetext', b.quotedValue);
            row.append(meter);
          }

          if (b.resetText) {
            const rst = quotaDomEl(doc, 'div', 'provider-bucket-reset');
            rst.dataset['providerId'] = card.providerId;
            rst.dataset['bucketId'] = b.id;
            rst.textContent = b.resetText;
            if (b.resetTitle) rst.title = b.resetTitle;
            row.append(rst);
          }

          list.append(row);
        }
        gEl.append(list);
        body.append(gEl);
      }
      art.append(body);
    } else if (!card.statusMessage) {
      const empty = quotaDomEl(doc, 'p', 'provider-note');
      empty.dataset['tone'] = 'neutral';
      empty.textContent = `${MISSING_VALUE} No quota buckets reported.`;
      art.append(empty);
    }

    if (card.sourceLabel || card.sourceUrl) {
      const foot = quotaDomEl(doc, 'footer', 'provider-foot');
      if (card.sourceUrl) {
        const link = quotaDomEl(doc, 'a', 'provider-source-link');
        link.href = card.sourceUrl;
        link.target = '_blank';
        link.rel = 'noopener noreferrer';
        link.textContent = card.sourceLabel || 'Source';
        foot.append(link);
      } else if (card.sourceLabel) {
        const src = quotaDomEl(doc, 'span', 'provider-source');
        src.textContent = `Source: ${card.sourceLabel}`;
        foot.append(src);
      }
      art.append(foot);
    }

    grid.append(art);
  }
  section.append(grid);
  return section;
}

const wrapSigs = new WeakMap<HTMLElement, string>();

function tabIdFromWidgetSlot(slot: string, kind: string): string {
  const prefix = `${QUOTA_TAB_WIDGET_SLOT_PREFIX}:`;
  if (slot.startsWith(prefix)) {
    return normalizeQuotaTabId(slot.slice(prefix.length));
  }
  const dot = kind.indexOf('.');
  return normalizeQuotaTabId(dot > 0 ? kind.slice(0, dot) : kind);
}

function pickDeclaredWidget(
  declared: string | null,
  registry: WidgetRegistry | null | undefined,
  host: QuotaTabPluginHost | null | undefined,
  disabled: ReadonlySet<string>,
): string | null {
  const safe = parseSafeWidgetKind(declared);
  if (!safe || isWidgetPluginDisabled(safe, disabled)) return null;
  if (registry?.has(safe)) return safe;
  if (registry && typeof host?.ensurePlugin === 'function') return safe;
  return null;
}

/**
 * Projects one Quota UI tab per provider from `QuotaProfile` rows (`meta.provider_quota`,
 * `meta.quota_tab`, and shared-slot buckets) plus any provider-contributed `WidgetRegistry`
 * widgets registered on `models.quota.tab` or `models.quota.tab:<id>`.
 */
export function projectQuotaProviderTabs(
  snapshot: QuotaSnapshot,
  registry?: WidgetRegistry | null,
  host?: QuotaTabPluginHost | null,
): readonly ProjectedQuotaProviderTab[] {
  const disabled = readDisabledPlugins(host);
  const widgetByTab = new Map<string, { readonly kind: string; readonly title: string; readonly order: number }>();
  if (registry) {
    for (const rec of registry.list()) {
      const slot = rec.slot || rec.manifest.slot || '';
      if (slot !== QUOTA_TAB_WIDGET_SLOT_PREFIX && !slot.startsWith(`${QUOTA_TAB_WIDGET_SLOT_PREFIX}:`)) {
        continue;
      }
      const safeKind = parseSafeWidgetKind(rec.manifest.kind);
      if (!safeKind || isWidgetPluginDisabled(safeKind, disabled)) continue;
      const tid = tabIdFromWidgetSlot(slot, safeKind);
      if (!tid || widgetByTab.has(tid)) continue;
      const ord = Number.isFinite(rec.order) ? Math.max(0, Math.trunc(rec.order)) : PQ_DEFAULT_SORT;
      widgetByTab.set(tid, { kind: safeKind, title: pqCleanText(rec.manifest.title) || tid, order: ord });
    }
  }

  interface TabDraft {
    id: string;
    label: string;
    sortOrder: number;
    hasExplicitLabel: boolean;
    hasExplicitTabId: boolean;
    declaredWidget: string | null;
    bucketKeys: string[];
    slotBucketKeys: string[];
    dialSources: Set<string>;
    card: ProjectedProviderQuotaCard | null;
  }

  const byId = new Map<string, TabDraft>();
  const dialByBucket = new Map<string, string>();
  for (const b of snapshot.visibleBuckets) {
    const src = (b.dial?.source ?? b.meta.dial?.source ?? '').trim().toLowerCase();
    if (src) dialByBucket.set(b.bucketKey, src);
  }

  // 1. Provider-native cards (`meta.provider_quota`) -> one tab per `meta.quota_tab.id` or `provider_id`.
  for (const card of projectProviderQuotaCards(snapshot)) {
    const id = cardTabId(card);
    if (!id) continue;
    const label = card.tabLabel ?? card.displayName;
    const order = card.tabSortOrder ?? card.sortOrder;
    const declaredW = pickDeclaredWidget(card.tabWidget, registry, host, disabled);
    let draft = byId.get(id);
    if (!draft) {
      draft = {
        id,
        label,
        sortOrder: order,
        hasExplicitLabel: card.tabLabel !== null,
        hasExplicitTabId: card.tabId !== null,
        declaredWidget: declaredW,
        bucketKeys: [],
        slotBucketKeys: [],
        dialSources: new Set(),
        card,
      };
      byId.set(id, draft);
    } else {
      if (card.tabLabel && !draft.hasExplicitLabel) {
        draft.label = card.tabLabel;
        draft.hasExplicitLabel = true;
      }
      if (card.tabId !== null) draft.hasExplicitTabId = true;
      if (order < draft.sortOrder) draft.sortOrder = order;
      draft.declaredWidget ??= declaredW;
    }
    for (const bk of card.bucketKeys) {
      if (!draft.bucketKeys.includes(bk)) draft.bucketKeys.push(bk);
      const ds = dialByBucket.get(bk);
      if (ds) draft.dialSources.add(ds);
    }
  }

  // 2. Shared-slot pools grouped by `meta.quota_tab.id` (provider-declared tab ID) or fallback `slots`.
  //    Shared-slot buckets never merge into a `ProviderQuotaReport` tab of the same `provider` unless
  //    they explicitly set `meta.quota_tab.id` matching that tab's ID.
  for (const b of snapshot.visibleBuckets) {
    if (b.hidden || !b.providerEnabled || b.scopeCategory !== 'shared-slot') continue;
    const qtm = parseQuotaTabMeta(b.meta.quotaTab);
    const id = qtm?.id || 'slots';
    const label = qtm?.label || 'Slots';
    const order = qtm?.sortOrder ?? 0;
    const declaredW = pickDeclaredWidget(qtm?.widget ?? null, registry, host, disabled);
    let draft = byId.get(id);
    if (!draft) {
      draft = {
        id,
        label,
        sortOrder: order,
        hasExplicitLabel: Boolean(qtm?.label && qtm.label !== id),
        hasExplicitTabId: Boolean(qtm?.id),
        declaredWidget: declaredW,
        bucketKeys: [],
        slotBucketKeys: [],
        dialSources: new Set(),
        card: null,
      };
      byId.set(id, draft);
    } else if (!draft.card || qtm?.id) {
      if (qtm?.label && qtm.label !== id && !draft.hasExplicitLabel) {
        draft.label = qtm.label;
        draft.hasExplicitLabel = true;
      }
      if (qtm?.sortOrder !== null && qtm?.sortOrder !== undefined) {
        if (qtm.sortOrder < draft.sortOrder) draft.sortOrder = qtm.sortOrder;
      } else if (!draft.card && order < draft.sortOrder) {
        draft.sortOrder = order;
      }
      draft.declaredWidget ??= declaredW;
    } else {
      // Unlabeled shared-slot pool collides with a provider tab literally named `slots` without
      // an explicit `meta.quota_tab.id`; keep it isolated under a distinct slot tab key.
      const altId = 'shared-slots';
      draft = byId.get(altId);
      if (!draft) {
        draft = {
          id: altId,
          label: 'Slots',
          sortOrder: 0,
          hasExplicitLabel: false,
          hasExplicitTabId: false,
          declaredWidget: null,
          bucketKeys: [],
          slotBucketKeys: [],
          dialSources: new Set(),
          card: null,
        };
        byId.set(altId, draft);
      }
    }
    if (!draft.bucketKeys.includes(b.bucketKey)) draft.bucketKeys.push(b.bucketKey);
    if (!draft.slotBucketKeys.includes(b.bucketKey)) draft.slotBucketKeys.push(b.bucketKey);
    const ds = dialByBucket.get(b.bucketKey);
    if (ds) draft.dialSources.add(ds);
  }

  const tabs: ProjectedQuotaProviderTab[] = [];
  for (const draft of byId.values()) {
    const regW = widgetByTab.get(draft.id);
    const widgetKind = draft.declaredWidget ?? regW?.kind ?? null;
    const baseKind: QuotaProviderTabKind = draft.slotBucketKeys.length > 0 && !draft.card ? 'shared-slot' : 'provider';
    tabs.push(
      frz({
        id: draft.id,
        label: draft.label,
        sortOrder: draft.sortOrder,
        kind: widgetKind ? 'widget' : baseKind,
        widgetKind,
        bucketKeys: frz(draft.bucketKeys),
        slotBucketKeys: frz(draft.slotBucketKeys),
        dialSources: frz([...draft.dialSources]),
        card: draft.card,
      }),
    );
  }

  // 3. Standalone provider-registered custom tab widgets with no matching QuotaProfile row yet.
  for (const [id, w] of widgetByTab) {
    if (byId.has(id)) continue;
    tabs.push(
      frz({
        id,
        label: w.title,
        sortOrder: w.order,
        kind: 'widget',
        widgetKind: w.kind,
        bucketKeys: frz([]),
        slotBucketKeys: frz([]),
        dialSources: frz([]),
        card: null,
      }),
    );
  }

  tabs.sort(
    (a, b) =>
      a.sortOrder - b.sortOrder ||
      a.label.localeCompare(b.label) ||
      a.id.localeCompare(b.id),
  );
  return frz(tabs);
}

function findPrimarySlotTab(tabs: readonly ProjectedQuotaProviderTab[]): ProjectedQuotaProviderTab | null {
  return (
    tabs.find((t) => t.kind === 'shared-slot') ??
    tabs.find((t) => t.slotBucketKeys.length > 0) ??
    null
  );
}

/** Resolves the default Quota tab: `snap.pill.dialSource` -> `hasSharedSlotDefault(snap)` primary slot tab -> first tab. */
export function resolveDefaultQuotaTab(
  tabs: readonly ProjectedQuotaProviderTab[],
  snapshot?: QuotaSnapshot | null,
): ProjectedQuotaProviderTab | null {
  if (tabs.length === 0) return null;
  if (snapshot) {
    const dialSrc = snapshot.pill.dialSource?.trim().toLowerCase() ?? '';
    if (dialSrc) {
      const byId = tabs.find((t) => t.id === dialSrc);
      if (byId) return byId;
      const bySlotDial = tabs.find((t) => t.slotBucketKeys.length > 0 && t.dialSources.includes(dialSrc));
      if (bySlotDial) return bySlotDial;
      const byAnyDial = tabs.find((t) => t.dialSources.includes(dialSrc));
      if (byAnyDial) return byAnyDial;
    }
    if (hasSharedSlotDefault(snapshot)) {
      const primarySlot = findPrimarySlotTab(tabs);
      if (primarySlot) return primarySlot;
    }
  }
  return tabs[0]!;
}

/** Resolves the active provider tab from a requested URL/user tab against the live tab list. */
export function resolveActiveQuotaTab(
  tabs: readonly ProjectedQuotaProviderTab[],
  requestedTab: string,
  snapshot?: QuotaSnapshot | null,
): ProjectedQuotaProviderTab | null {
  if (tabs.length === 0) return null;
  const raw = typeof requestedTab === 'string' ? requestedTab.trim().toLowerCase() : '';
  if (raw === 'slots' || isLegacyQuotaTab(raw)) {
    return tabs.find((t) => t.id === 'slots' && t.slotBucketKeys.length > 0)
      ?? findPrimarySlotTab(tabs)
      ?? tabs[0]!;
  }
  const want = normalizeQuotaTabId(raw);
  if (want) {
    const exact = tabs.find((t) => t.id === want);
    if (exact) return exact;
  }
  return resolveDefaultQuotaTab(tabs, snapshot);
}

/**
 * Projects, filters, and renders/patches `[data-part="provider-panel-wrap"]` for either a single
 * active provider tab (`activeTabId`) or all matching provider cards.
 */
export function sync(
  wrap: HTMLElement,
  snap: QuotaSnapshot,
  query: string,
  hasSlots: boolean,
  activeTabId?: string | null,
): readonly [number, number] {
  const all = projectProviderQuotaCards(snap);
  const wantId = activeTabId ? normalizeQuotaTabId(activeTabId) : '';
  const scoped = wantId ? all.filter((c) => cardTabId(c) === wantId) : all;
  const cards = filterProviderQuotaCards(scoped, query, { narrowBuckets: Boolean(wantId) });
  if (cards.length === 0) {
    wrap.hidden = true;
    wrapSigs.delete(wrap);
    if (wrap.childElementCount) wrap.replaceChildren();
    return [scoped.length, 0];
  }
  wrap.hidden = false;
  const meta = providerQuotaSignature(cards);
  const showHeading = !wantId && hasSlots;
  const sig = `${showHeading ? '1' : '0'}|${wantId}|${meta.sig}`;
  if (sig === wrapSigs.get(wrap) && wrap.childElementCount > 0) {
    patchProviderQuotaAges(wrap, meta);
  } else {
    wrapSigs.set(wrap, sig);
    wrap.replaceChildren(
      renderProviderQuotaPanel(wrap.ownerDocument, cards, { showHeading }),
    );
  }
  return [scoped.length, cards.length];
}

export type WidgetTabMountStatus = 'active' | 'loading' | 'fallback' | 'error';

interface MountedTabSlot {
  kind: string;
  tabId: string;
  ac: AbortController;
  mounted: MountedWidget | null;
  status: WidgetTabMountStatus;
  latestParams: Readonly<Record<string, string>>;
  latestTainted: boolean;
  errorText: string;
}

const mountedTabSlots = new WeakMap<HTMLElement, MountedTabSlot>();

/** Unmounts any active custom provider Quota tab widget attached to `wrap`. */
export function unmountWidgetTab(wrap: HTMLElement): void {
  const prev = mountedTabSlots.get(wrap);
  if (prev) {
    mountedTabSlots.delete(wrap);
    prev.ac.abort();
    prev.mounted?.unmount();
  }
  wrap.hidden = true;
  delete wrap.dataset['tabId'];
  delete wrap.dataset['widgetKind'];
  wrap.removeAttribute('data-widget');
  wrap.removeAttribute('data-tainted');
  wrap.removeAttribute('aria-busy');
  if (wrap.childElementCount) wrap.replaceChildren();
}

/** Clears a cached `error`/`fallback` widget state so an explicit Refresh retries mounting. */
export function resetFailedWidgetTab(wrap: HTMLElement): boolean {
  const cur = mountedTabSlots.get(wrap);
  if (cur && (cur.status === 'error' || cur.status === 'fallback')) {
    unmountWidgetTab(wrap);
    return true;
  }
  return false;
}

/**
 * Lazily ensures, mounts, or updates a provider-contributed `WidgetRegistry` Quota tab page inside
 * `wrap`. Calls `host.ensurePlugin(plugin)` only when the tab is activated and the plugin is not
 * disabled, and invokes `onStateChange` when an async ensure/mount transitions to `fallback` or
 * `error` so the caller can render the data-driven panel or a calm `<imp-state-card>`.
 */
export function syncWidgetTab(
  wrap: HTMLElement,
  registry: WidgetRegistry | null,
  tab: ProjectedQuotaProviderTab,
  params: {
    readonly window: QuotaWindowId;
    readonly query: string;
    readonly readOnly: boolean;
    readonly host?: QuotaTabPluginHost | null;
    readonly onStateChange?: () => void;
  },
): WidgetTabMountStatus {
  const safeKind = parseSafeWidgetKind(tab.widgetKind);
  const disabled = readDisabledPlugins(params.host);
  if (!registry || !safeKind || isWidgetPluginDisabled(safeKind, disabled)) {
    unmountWidgetTab(wrap);
    return 'fallback';
  }
  const hasDataFallback = tab.card !== null || tab.slotBucketKeys.length > 0;
  const widgetParams = frz({
    view: 'quota',
    tab: tab.id,
    provider: tab.card?.providerId ?? tab.id,
    window: params.window,
    q: params.query,
  });
  const cur = mountedTabSlots.get(wrap);
  if (cur && cur.kind === safeKind && cur.tabId === tab.id) {
    const sameParams =
      (a: Readonly<Record<string, string>>, b: Readonly<Record<string, string>>): boolean =>
        a['view'] === b['view'] &&
        a['tab'] === b['tab'] &&
        a['provider'] === b['provider'] &&
        a['window'] === b['window'] &&
        a['q'] === b['q'];
    if (cur.status === 'fallback') {
      if (!registry.has(safeKind)) {
        wrap.hidden = true;
        return 'fallback';
      }
      // Plugin became registered after an earlier missing probe; proceed to mount below.
    } else if (cur.status === 'error') {
      wrap.hidden = true;
      return 'error';
    } else {
      const changed = !sameParams(cur.latestParams, widgetParams);
      if (changed) cur.latestParams = widgetParams;
      cur.latestTainted = params.readOnly;
      wrap.hidden = false;
      if (cur.mounted) {
        cur.mounted.setTainted(params.readOnly);
        if (changed) cur.mounted.setParams(widgetParams);
      }
      return cur.status;
    }
  }
  const canEnsure = !registry.has(safeKind) && typeof params.host?.ensurePlugin === 'function';
  if (!registry.has(safeKind) && !canEnsure) {
    unmountWidgetTab(wrap);
    return 'fallback';
  }
  unmountWidgetTab(wrap);
  wrap.hidden = false;
  wrap.dataset['tabId'] = tab.id;
  wrap.dataset['widgetKind'] = safeKind;
  wrap.setAttribute('aria-busy', 'true');
  const ac = new AbortController();
  const mountRoot = wrap.ownerDocument.createElement('div');
  mountRoot.dataset['part'] = 'widget-panel-host';
  wrap.replaceChildren(mountRoot);
  const slot: MountedTabSlot = {
    kind: safeKind,
    tabId: tab.id,
    ac,
    mounted: null,
    status: 'loading',
    latestParams: widgetParams,
    latestTainted: params.readOnly,
    errorText: '',
  };
  mountedTabSlots.set(wrap, slot);

  const isCurrent = (): boolean => !ac.signal.aborted && mountedTabSlots.get(wrap) === slot;
  const finishFailure = (status: 'fallback' | 'error', err?: unknown): void => {
    if (!isCurrent()) return;
    slot.status = status;
    slot.errorText = err instanceof Error ? pqCleanText(err.message).slice(0, 160) : '';
    wrap.hidden = true;
    wrap.removeAttribute('aria-busy');
    wrap.replaceChildren();
    params.onStateChange?.();
  };

  void (async () => {
    if (!registry.has(safeKind)) {
      const plugin = widgetPluginOf(safeKind);
      if (!plugin || isWidgetPluginDisabled(safeKind, readDisabledPlugins(params.host))) {
        finishFailure('fallback');
        return;
      }
      try {
        await params.host?.ensurePlugin?.(plugin);
      } catch (err) {
        finishFailure(hasDataFallback ? 'fallback' : 'error', err);
        return;
      }
      if (!isCurrent()) return;
      if (isWidgetPluginDisabled(safeKind, readDisabledPlugins(params.host)) || !registry.has(safeKind)) {
        finishFailure(hasDataFallback ? 'fallback' : 'error');
        return;
      }
    }
    const startParams = slot.latestParams;
    const startTainted = slot.latestTainted;
    try {
      const mw = await registry.mount({
        kind: safeKind,
        paneId: `quota-tab:${tab.id}`,
        root: mountRoot,
        signal: ac.signal,
        params: startParams,
        tainted: startTainted,
      });
      if (!isCurrent()) {
        mw.unmount();
        return;
      }
      slot.mounted = mw;
      slot.status = 'active';
      wrap.removeAttribute('aria-busy');
      if (slot.latestTainted !== startTainted) mw.setTainted(slot.latestTainted);
      if (slot.latestParams !== startParams) mw.setParams(slot.latestParams);
    } catch (err) {
      finishFailure('error', err);
    }
  })();
  return 'loading';
}

function scrollActiveTabIntoView(tabBar: HTMLElement, activeId: string): void {
  const btn =
    [...tabBar.querySelectorAll<HTMLElement>('[role="tab"]')].find(
      (b) => (b.dataset['tabId'] ?? b.getAttribute('data-tab') ?? '') === activeId || b.getAttribute('aria-selected') === 'true',
    ) ?? null;
  btn?.scrollIntoView?.({ block: 'nearest', inline: 'nearest' });
}

/**
 * Computes and synchronizes the active Quota provider tab page (`widget`, `provider`, or
 * `shared-slot`) plus standalone `<imp-tabs>` bar, returning structured instructions for `quota.ts`.
 */
export function syncQuotaViewTabs(opts: {
  readonly view: HTMLElement;
  readonly snap: QuotaSnapshot;
  readonly registry: WidgetRegistry | null;
  readonly host?: QuotaTabPluginHost | null;
  readonly requestedTab: string;
  readonly query: string;
  readonly window: QuotaWindowId;
  readonly readOnly: boolean;
  readonly inShell: boolean;
  readonly tabBar: ImpTabs;
  readonly pWrap: HTMLElement;
  readonly wWrap: HTMLElement;
  readonly onWidgetStateChange?: () => void;
}): {
  readonly tabs: readonly ProjectedQuotaProviderTab[];
  readonly activeTab: ProjectedQuotaProviderTab | null;
  readonly mode: 'widget' | 'provider' | 'shared-slot';
  readonly slotKeys: readonly string[] | null;
  readonly providerShown: boolean;
  readonly providerTotal: number;
  readonly showSearch: boolean;
  readonly empty: null | {
    readonly kind: 'empty' | 'error';
    readonly icon: string;
    readonly title: string;
    readonly desc: string;
    readonly action: 'clear' | 'refresh';
    readonly btn: string;
  };
} {
  const tabs = projectQuotaProviderTabs(opts.snap, opts.registry, opts.host);
  const activeTab = resolveActiveQuotaTab(tabs, opts.requestedTab, opts.snap);
  if (activeTab) opts.view.dataset['activeTab'] = activeTab.id;
  else delete opts.view.dataset['activeTab'];

  const showBar = !opts.inShell && tabs.length > 1;
  opts.tabBar.hidden = !showBar;
  if (showBar && activeTab) {
    const next = tabs.map((t) => ({ id: t.id, label: t.label }));
    const same =
      opts.tabBar.tabs.length === next.length &&
      opts.tabBar.tabs.every((t, i) => t.id === next[i]!.id && t.label === next[i]!.label);
    if (!same) opts.tabBar.tabs = next;
    const valChanged = opts.tabBar.value !== activeTab.id;
    if (valChanged) opts.tabBar.value = activeTab.id;
    if (!same || valChanged) scrollActiveTabIntoView(opts.tabBar, activeTab.id);
  }

  const hideP = (): void => {
    if (!opts.pWrap.hidden || opts.pWrap.childElementCount) {
      opts.pWrap.hidden = true;
      wrapSigs.delete(opts.pWrap);
      opts.pWrap.replaceChildren();
    }
  };
  const q = opts.query.trim();

  if (activeTab?.kind === 'widget') {
    const status = syncWidgetTab(opts.wWrap, opts.registry, activeTab, {
      window: opts.window,
      query: q,
      readOnly: opts.readOnly,
      ...(opts.host !== undefined ? { host: opts.host } : {}),
      ...(opts.onWidgetStateChange ? { onStateChange: opts.onWidgetStateChange } : {}),
    });
    const hasDataFallback = activeTab.card !== null || activeTab.slotBucketKeys.length > 0;
    if (status === 'active' || status === 'loading') {
      hideP();
      return {
        tabs,
        activeTab,
        mode: 'widget',
        slotKeys: null,
        providerShown: false,
        providerTotal: 0,
        showSearch: opts.query.length > 0,
        empty: null,
      };
    }
    if (status === 'error' || !hasDataFallback) {
      hideP();
      return {
        tabs,
        activeTab,
        mode: 'widget',
        slotKeys: null,
        providerShown: false,
        providerTotal: 0,
        showSearch: opts.query.length > 0,
        empty: {
          kind: 'error',
          icon: '',
          title: `${activeTab.label} unavailable`,
          desc: 'This provider quota tab could not be loaded. Refresh to try again.',
          action: 'refresh',
          btn: 'Retry',
        },
      };
    }
    // `status === 'fallback'` with a data-driven card or shared-slot buckets: keep the cached
    // fallback slot hidden in `wWrap` (so we don't re-invoke `ensurePlugin` on every tick) and
    // fall through to render the provider's data-driven panel.
  } else {
    unmountWidgetTab(opts.wWrap);
  }

  const hasCard = activeTab?.card !== null && activeTab?.card !== undefined;
  const hasSlotKeys = Boolean(activeTab && activeTab.slotBucketKeys.length > 0);

  if (activeTab && hasCard) {
    const [pTot, pShow] = sync(opts.pWrap, opts.snap, q, hasSlotKeys, activeTab.id);
    if (hasSlotKeys) {
      // Provider card and shared-slot buckets explicitly sharing the same `meta.quota_tab.id`.
      return {
        tabs,
        activeTab,
        mode: 'shared-slot',
        slotKeys: activeTab.slotBucketKeys,
        providerShown: pShow > 0,
        providerTotal: pTot,
        showSearch: opts.query.length > 0,
        empty: null,
      };
    }
    return {
      tabs,
      activeTab,
      mode: 'provider',
      slotKeys: null,
      providerShown: pShow > 0,
      providerTotal: pTot,
      showSearch: opts.query.length > 0 && pTot > 0,
      empty:
        pShow > 0
          ? null
          : pTot > 0 && q
            ? {
                kind: 'empty',
                icon: 'search',
                title: 'No matching quota',
                desc: `No ${activeTab.label} quota buckets match the current filter.`,
                action: 'clear',
                btn: 'Clear filters',
              }
            : {
                kind: 'empty',
                icon: 'gauge',
                title: `No ${activeTab.label} quota`,
                desc: 'No quota telemetry has been reported for this provider yet.',
                action: 'refresh',
                btn: 'Refresh',
              },
    };
  }

  hideP();
  return {
    tabs,
    activeTab,
    mode: 'shared-slot',
    slotKeys: activeTab && hasSlotKeys ? activeTab.slotBucketKeys : null,
    providerShown: false,
    providerTotal: 0,
    showSearch: false,
    empty: null,
  };
}

/** Builds the topbar `tabs` descriptor for `imp-workbench-view-actions` (null when <= 1 tab). */
export function buildTopbarProviderTabs(
  tabs: readonly ProjectedQuotaProviderTab[],
  requestedTab: string,
  onChange: (id: string) => void,
  snapshot?: QuotaSnapshot | null,
): {
  readonly sig: string;
  readonly tabs: null | {
    readonly ariaLabel: string;
    readonly value: string;
    readonly items: readonly { readonly id: string; readonly label: string }[];
    readonly onChange: (id: string) => void;
  };
} {
  if (tabs.length <= 1) return { sig: '', tabs: null };
  const act = resolveActiveQuotaTab(tabs, requestedTab, snapshot) ?? tabs[0]!;
  return {
    sig: `${act.id}|${tabs.map((t) => `${t.id}:${t.label}`).join(',')}`,
    tabs: {
      ariaLabel: 'Quota providers',
      value: act.id,
      items: tabs.map((t) => ({ id: t.id, label: t.label })),
      onChange,
    },
  };
}

export function hasRegisteredQuotaTabs(
  registry: WidgetRegistry | null,
  host?: QuotaTabPluginHost | null,
): boolean {
  if (!registry) return false;
  const disabled = readDisabledPlugins(host);
  for (const r of registry.list()) {
    const s = r.slot || r.manifest.slot || '';
    if (s !== QUOTA_TAB_WIDGET_SLOT_PREFIX && !s.startsWith(`${QUOTA_TAB_WIDGET_SLOT_PREFIX}:`)) continue;
    const safeKind = parseSafeWidgetKind(r.manifest.kind);
    if (!safeKind || isWidgetPluginDisabled(safeKind, disabled)) continue;
    if (tabIdFromWidgetSlot(s, safeKind)) return true;
  }
  return false;
}

/** Builds omnibox page-search entries for visible provider quota cards and standalone widget tabs. */
export function search(
  snap: QuotaSnapshot,
  wrap: HTMLElement | null,
  onSelectTab?: (tabId: string) => void,
  tabs?: readonly ProjectedQuotaProviderTab[],
): PageSearchItem[] {
  const out: PageSearchItem[] = projectProviderQuotaCards(snap).map((c) => {
    const tabId = cardTabId(c);
    return {
      id: `quota:provider:${c.providerId}`,
      label: c.tabLabel ?? c.displayName,
      description: [c.planLabel, c.authLabel, c.freshnessText].filter(Boolean).join(' · '),
      category: 'Quota',
      icon: 'gauge',
      badge: 'Provider',
      keywords: [c.providerId, c.displayName, tabId, c.status, ...c.buckets.map((b) => b.label)],
      onSelect: () => {
        if (onSelectTab && tabId) onSelectTab(tabId);
        if (!wrap) return;
        for (const el of wrap.querySelectorAll<HTMLElement>('[data-part="provider-card"]')) {
          if (el.dataset['providerId'] === c.providerId) {
            el.scrollIntoView({ block: 'nearest' });
            el.focus({ preventScroll: true });
            break;
          }
        }
      },
    };
  });
  if (tabs) {
    for (const t of tabs) {
      if (t.kind !== 'widget' || t.card || t.slotBucketKeys.length > 0) continue;
      out.push({
        id: `quota:tab:${t.id}`,
        label: t.label,
        description: 'Provider quota tab',
        category: 'Quota',
        icon: 'gauge',
        badge: 'Provider',
        keywords: [t.id, t.label],
        onSelect: () => { onSelectTab?.(t.id); },
      });
    }
  }
  return out;
}

// ── Lazy-loaded Quota pool detail drawer body renderer ───────────────────────────────────────────

const DRW_WIN_META: readonly { readonly key: QuotaWindowKey; readonly label: string }[] = [
  { key: 'w5m', label: '5m' },
  { key: 'w1h', label: '1h' },
  { key: 'w6h', label: '6h' },
  { key: 'w24h', label: '24h' },
  { key: 'w7d', label: '7d' },
  { key: 'peak_hour', label: 'Peak 1h' },
];

const DRW_HEALTH_TITLES: Readonly<Record<string, string>> = {
  blocked: 'Blocked',
  exhausted: 'Exhausted',
  danger: 'Critical',
  warn: 'Low',
  unmetered: 'Unmetered',
};

function drwFormatCompactPct(pct: number): string {
  if (!Number.isFinite(pct) || pct < 0) return MISSING_VALUE;
  const r = Math.round(pct * 100) / 100;
  if (r === 0) return '0%';
  if (Math.abs(r - Math.round(r)) < 1e-6) return `${Math.round(r)}%`;
  const r1 = Math.round(r * 10) / 10;
  if (Math.abs(r - r1) < 1e-6 || r >= 100) return `${r1.toFixed(1)}%`;
  return `${r.toFixed(2)}%`;
}

function drwFormatMetric5mCardDetail(m: ProjectedMetric5m): string {
  if (m.state === 'stale') return m.summaryText;
  if (m.state === 'unknown') return `${MISSING_VALUE} · not reported in last 5m`;
  const parts: string[] = [];
  if (m.rawPairText) {
    parts.push(m.shareLimit !== null ? `${m.rawPairText} level` : m.rawPairText);
  } else if (m.shareLimit !== null) {
    parts.push(`${drwFormatCompactPct(m.shareLimit * 100)} level`);
  }
  const unit = m.unit && m.unit !== '%' ? m.unit : null;
  const isRate = unit !== null && unit.includes('/');
  const fmtAmt = (v: number): string =>
    isRate ? formatRate(v, { unit: unit! }) : unit ? `${formatSI(v)} ${unit}` : formatSI(v);
  if (m.usage !== null && unit !== null) parts.push(`You ${fmtAmt(m.usage)}`);
  if (m.level !== null && unit !== null) {
    const floorNote = m.minFloor !== null && m.minFloor > 0 ? ` (floor ${fmtAmt(m.minFloor)})` : '';
    parts.push(`Cap ${fmtAmt(m.level)}${floorNote}`);
  }
  if (m.pool !== null && unit !== null) parts.push(`Pool ${fmtAmt(m.pool)}`);
  return parts.join(' · ') || m.summaryText;
}

const drwBadge = (
  doc: Document,
  text: string,
  opts: { readonly size?: string; readonly tone?: string; readonly variant?: string; readonly dot?: boolean } = {},
): ImpBadge => {
  const b = doc.createElement('imp-badge') as ImpBadge;
  if (opts.size) b.setAttribute('size', opts.size);
  if (opts.tone) b.setAttribute('tone', opts.tone);
  if (opts.variant) b.setAttribute('variant', opts.variant);
  if (opts.dot) b.setAttribute('dot', '');
  b.textContent = text;
  return b;
};

const drwMeter = (
  doc: Document,
  value: number,
  label: string,
  opts: { readonly tone?: 'ok' | 'warn' | 'danger'; readonly thresholds?: boolean } = {},
): ImpMeter => {
  const m = doc.createElement('imp-meter') as ImpMeter;
  m.min = 0;
  m.max = 100;
  m.value = Math.min(100, Math.max(0, value));
  if (opts.tone) m.tone = opts.tone;
  if (opts.thresholds) {
    m.warnAt = 75;
    m.dangerAt = 90;
  }
  m.label = label;
  return m;
};

const drwIcon = (doc: Document, name: string): HTMLElement => {
  const ic = doc.createElement('imp-icon');
  ic.setAttribute('name', name);
  ic.setAttribute('size', 'sm');
  return ic;
};

const drwSec = (doc: Document, heading: string, attrs?: Readonly<Record<string, string>>): HTMLElement => {
  const s = quotaDomEl(doc, 'section', 'section');
  s.dataset['impStickySection'] = '1';
  if (attrs) for (const [k, v] of Object.entries(attrs)) s.setAttribute(k, v);
  const h = quotaDomEl(doc, 'h3', 'section-title', heading);
  h.classList.add('imp-section-sticky-head');
  h.dataset['impStickyHead'] = '1';
  h.dataset['impStickyCollapsed'] = 'false';
  s.append(h);
  return s;
};

function drwMetrics5mList(doc: Document, bucket: ProjectedBucket): HTMLDivElement {
  const dimList = quotaDomEl(doc, 'div', 'dim-list');
  const peakId = bucket.maxMetric5m?.id ?? null;
  for (const m of bucket.metrics5m) {
    const card = quotaDomEl(doc, 'div', 'dim-card');
    card.dataset['dim'] = m.id;
    card.dataset['state'] = m.state;
    card.dataset['tone'] = m.tone;
    if (peakId === m.id && m.pctOfLevel !== null) card.dataset['peak'] = '';
    const top = quotaDomEl(doc, 'div', 'dim-top');
    top.append(
      quotaDomEl(doc, 'span', 'dim-label', m.label),
      quotaDomEl(
        doc,
        'span',
        'dim-prox',
        m.state === 'blocked' ? 'Blocked' : m.pctOfLevel !== null ? `${m.pctText} of ${m.levelText}` : MISSING_VALUE,
      ),
    );
    card.append(top);
    if (m.pctOfLevel !== null) card.append(drwMeter(doc, m.pctOfLevel, `${m.label} 5m usage of level`, { thresholds: true }));
    card.append(quotaDomEl(doc, 'div', 'dim-detail', drwFormatMetric5mCardDetail(m)));
    dimList.append(card);
  }
  return dimList;
}

function drwHealthTitle(b: ProjectedBucket): string {
  if (b.health === 'stale') return b.windowExpired ? 'Reset passed' : 'Stale';
  return DRW_HEALTH_TITLES[b.health] ?? 'Healthy';
}

function drwKvRow(doc: Document, label: string, value: string, hint?: string): HTMLDivElement {
  const row = quotaDomEl(doc, 'div', 'kv-row');
  const dd = quotaDomEl(doc, 'dd', undefined, value);
  if (hint) {
    dd.title = hint;
    dd.setAttribute('aria-label', `${value === MISSING_VALUE ? 'Not available' : value} — ${hint}`);
  }
  row.append(quotaDomEl(doc, 'dt', undefined, label), dd);
  return row;
}

function drwWindowTabs(
  doc: Document,
  bucket: ProjectedBucket,
  active: QuotaWindowId,
  onChange: (w: QuotaWindowId) => void,
): ImpTabs | null {
  const wr = bucket.slotDetail?.windowsRich;
  const gw = bucket.guardrail?.windows;
  const avail: Array<{ readonly id: QuotaWindowId; readonly label: string }> = [];
  if (bucket.metrics5m.length > 0 || wr?.w5m || gw?.w5m || bucket.guardrail) avail.push({ id: '5m', label: '5m' });
  if (wr?.w1h || gw?.w1h || (bucket.slotDetail?.series5m.length ?? 0) > 0) avail.push({ id: '1h', label: '1h' });
  if (wr?.w24h || gw?.w24h || (bucket.slotDetail?.series5m.length ?? 0) > 0) avail.push({ id: '24h', label: '24h' });
  if (wr?.w7d || gw?.w7d) avail.push({ id: '7d', label: '7d' });
  if (avail.length <= 1) return null;
  const tabs = doc.createElement('imp-tabs') as ImpTabs;
  tabs.variant = 'pill';
  tabs.tabs = avail;
  tabs.value = avail.some((t) => t.id === active) ? active : avail[0]!.id;
  tabs.setAttribute('data-part', 'drawer-window-tabs');
  tabs.setAttribute('aria-label', 'Drawer metric window');
  tabs.addEventListener('imp-change', (ev) => {
    onChange((ev as CustomEvent<TabsChangeDetail>).detail.value as QuotaWindowId);
  });
  return tabs;
}

function drwModelCard(
  host: QuotaDrawerRenderHost,
  m: ProjectedModel,
  currentDefault: string | null,
): HTMLDivElement {
  const { doc } = host;
  const card = quotaDomEl(doc, 'div', 'model-card');
  card.dataset['modelId'] = m.id;
  if (host.focusedModelId === m.id) card.setAttribute('data-highlighted', '');

  const info = quotaDomEl(doc, 'div', 'model-info');
  const top = quotaDomEl(doc, 'div', 'model-top');
  top.append(quotaDomEl(doc, 'span', 'model-name', m.displayName));

  if (m.isDefault) top.append(drwBadge(doc, 'Default', { size: 'sm', tone: 'accent' }));
  else if (m.isFallback) top.append(drwBadge(doc, 'Fallback', { size: 'sm', tone: 'neutral' }));
  if (m.inCooldown) {
    top.append(
      drwBadge(doc, m.cooldownRemainingMs !== null ? `Cooldown ${formatShortDuration(m.cooldownRemainingMs)}` : 'Cooldown', {
        size: 'sm',
        tone: 'danger',
        dot: true,
      }),
    );
  } else if (!m.available) {
    top.append(drwBadge(doc, 'Unavailable', { size: 'sm', tone: 'neutral' }));
  }

  const metaParts: string[] = [];
  if (m.maxTokens !== null && m.maxTokens > 0) metaParts.push(`${formatSI(m.maxTokens)} ctx`);
  if (m.costShorthand) metaParts.push(m.costShorthand);
  if (m.activeAgents > 0) metaParts.push(`${formatNumber(m.activeAgents)} active`);
  if (m.requestsWindow > 0) metaParts.push(`${formatSI(m.requestsWindow)} req`);
  if (m.tokensWindow > 0) metaParts.push(`${formatSI(m.tokensWindow)} tok`);
  if (m.cacheHitPct !== null) metaParts.push(`${formatPercent(m.cacheHitPct / 100, { maxDecimals: 0 })} cached`);

  info.append(top, quotaDomEl(doc, 'code', 'model-id', m.id));
  if (metaParts.length > 0) info.append(quotaDomEl(doc, 'span', 'model-meta', metaParts.join(' · ')));

  const actions = quotaDomEl(doc, 'div', 'model-actions');
  const agentsQuery = `model:${m.id}`;
  const agentsUrl = `?view=agents&q=${encodeURIComponent(agentsQuery)}`;
  const agentsBtn = doc.createElement('imp-button') as ImpButton;
  agentsBtn.variant = 'ghost';
  agentsBtn.size = 'sm';
  agentsBtn.setAttribute('data-part', 'agents-link');
  agentsBtn.dataset['href'] = agentsUrl;
  agentsBtn.textContent = m.activeAgents > 0 ? `Agents (${formatNumber(m.activeAgents)})` : 'Agents';
  agentsBtn.setAttribute('aria-label', `View agents using ${m.displayName}`);
  agentsBtn.addEventListener('click', () => {
    host.onNavigate({
      url: agentsUrl,
      view: 'agents',
      params: Object.freeze({ view: 'agents', q: agentsQuery }),
      model: m.id,
    });
  });
  actions.append(agentsBtn);

  if (!host.readOnly) {
    const btn = doc.createElement('imp-button') as ImpButton;
    btn.variant = m.isDefault ? 'ghost' : 'outline';
    btn.size = 'sm';
    btn.setAttribute('data-part', 'set-default');
    const off = host.offline;
    btn.disabled = m.isDefault || !m.available || off;
    if (off && !m.isDefault) btn.title = 'Unavailable offline';
    btn.textContent = m.isDefault ? 'Active' : 'Use default';
    btn.setAttribute(
      'aria-label',
      m.isDefault
        ? `${m.displayName} is the default model`
        : `Set ${m.displayName} as default model${off ? ' (Unavailable offline)' : ''}`,
    );
    btn.addEventListener('click', () => {
      if (m.isDefault || !m.available || host.readOnly || host.offline) return;
      host.onSetDefault({ modelId: m.id, previousModelId: currentDefault });
    });
    actions.append(btn);
  }

  card.append(info, actions);
  return card;
}

export function renderQuotaDrawerBody(host: QuotaDrawerRenderHost): void {
  const { doc, header, body, bucket, snap } = host;
  const savedScrollTop = host.scrollEl?.scrollTop ?? 0;
  if (!bucket || !snap) {
    header.replaceChildren();
    body.replaceChildren();
    return;
  }

  const titleRow = quotaDomEl(doc, 'div', 'title-row');
  titleRow.append(
    quotaDomEl(doc, 'h2', 'title', bucket.displayName),
    drwBadge(doc, drwHealthTitle(bucket), { tone: bucket.tone, dot: true }),
    drwBadge(doc, bucket.scopeLabel, { tone: 'neutral', variant: 'outline' }),
  );
  const subParts = [bucket.provider, bucket.surface, bucket.window, bucket.bucketKey].filter(Boolean);
  header.replaceChildren(titleRow, quotaDomEl(doc, 'p', 'subtitle', [...new Set(subParts)].join(' · ')));

  const sections: HTMLElement[] = [];

  const summarySec = drwSec(doc, 'Quota & telemetry');
  if (bucket.remainingPct !== null && !bucket.windowExpired && !bucket.isUnmetered) {
    summarySec.append(
      drwMeter(doc, bucket.remainingPct, `${bucket.displayName} remaining`, {
        tone: bucket.severity === 'danger' ? 'danger' : bucket.severity === 'warn' ? 'warn' : 'ok',
      }),
    );
  }

  const dl = quotaDomEl(doc, 'dl', 'kv-grid');
  if (!bucket.isUnmetered) {
    const max5mVal =
      bucket.maxMetric5m !== null
        ? `${bucket.maxMetric5m.summaryText} · ${bucket.maxMetric5m.label}`
        : bucket.hasStale5m
          ? `${MISSING_VALUE} (stale · >5m old)`
          : MISSING_VALUE;
    dl.append(drwKvRow(doc, 'Max 5m / level', max5mVal));
  }
  if (bucket.isUnmetered || bucket.remainingPct !== null || bucket.windowExpired || bucket.maxMetric5m === null) {
    dl.append(drwKvRow(doc, 'Remaining', bucket.remainingText));
  }
  if (!bucket.isUnmetered) {
    dl.append(drwKvRow(doc, 'Reset', bucket.resetText, bucket.resetExactText || undefined));
  }
  if (bucket.burnPctPerHr !== null) {
    dl.append(
      drwKvRow(
        doc,
        'Burn rate (1h)',
        `-${formatNumber(bucket.burnPctPerHr, { maxDecimals: 1 })}%/h${
          bucket.etaHrs !== null ? ` (~${formatShortDuration(bucket.etaHrs * 3_600_000)} to 0%)` : ''
        }`,
      ),
    );
  }
  if (bucket.circuitRemainingMs !== null) {
    dl.append(drwKvRow(doc, 'Cooldown', `Circuit open · ${formatShortDuration(bucket.circuitRemainingMs)}`));
  }
  if (bucket.rpmLimit !== null) dl.append(drwKvRow(doc, 'RPM ceiling', formatSI(bucket.rpmLimit)));
  if (bucket.tpmLimit !== null) dl.append(drwKvRow(doc, 'TPM ceiling', formatSI(bucket.tpmLimit)));
  if (bucket.utilizationPct15m !== null) {
    dl.append(drwKvRow(doc, '15m utilization', formatPercent(bucket.utilizationPct15m / 100, { decimals: 1 })));
  }
  dl.append(
    drwKvRow(
      doc,
      'User-quota 429s (1h)',
      bucket.errors429Text,
      bucket.errors429Tracked ? undefined : UNTRACKED_429_HINT,
    ),
  );
  if (bucket.capacity429Pct1h !== null) {
    dl.append(
      drwKvRow(
        doc,
        'Endpoint capacity 429s (1h)',
        formatPercent(bucket.capacity429Pct1h / 100, { decimals: 1 }),
        'Shared endpoint saturation, separate from user-quota 429s',
      ),
    );
  }
  dl.append(drwKvRow(doc, 'Freshness', bucket.freshnessText, `Stale after ${formatShortDuration(bucket.staleAfterMs)}`));
  summarySec.append(dl);
  sections.push(summarySec);

  if (bucket.constraintRows.length > 0) {
    const cSec = drwSec(
      doc,
      bucket.constraintRows.length === 1 ? 'Constraint' : `Constraints (${formatNumber(bucket.constraintRows.length)})`,
      { 'data-constraint-stack': String(bucket.constraintRows.length) },
    );
    for (const cr of bucket.constraintRows) {
      const card = quotaDomEl(doc, 'div', 'constraint-card');
      card.setAttribute('data-constraint-kind', cr.kind);
      card.setAttribute('data-constraint-id', cr.id);
      if (cr.unavailableReason !== null) card.setAttribute('data-unavailable-reason', cr.unavailableReason);
      if (cr.isDerived) card.setAttribute('data-derived', 'true');

      const head = quotaDomEl(doc, 'div', 'flag-strip');
      head.append(
        quotaDomEl(doc, 'strong', undefined, cr.label),
        drwBadge(doc, cr.kindLabel, { size: 'sm', variant: 'outline' }),
        drwBadge(doc, cr.primaryText, { size: 'sm', tone: cr.tone }),
      );
      if (cr.isDerived && cr.derivedLabel) {
        head.append(drwBadge(doc, `Derived · ${cr.derivedLabel}`, { size: 'sm', variant: 'outline' }));
      }
      card.append(head);

      if (cr.gaugeFraction !== null && cr.kind !== 'unmetered') {
        card.append(
          drwMeter(
            doc,
            cr.remainingPct !== null && (cr.kind === 'rolling_budget' || cr.kind === 'credit_balance')
              ? cr.remainingPct
              : cr.gaugeFraction * 100,
            cr.label,
            { tone: cr.tone === 'neutral' ? 'ok' : cr.tone },
          ),
        );
      }

      const metaBits = [cr.secondaryText, cr.resetText, cr.burnText, cr.etaText].filter(
        (s): s is string => s !== null && s.length > 0,
      );
      if (metaBits.length > 0) card.append(quotaDomEl(doc, 'p', 'subtitle', metaBits.join(' · ')));

      if (cr.subRows.length > 0) {
        const subDl = quotaDomEl(doc, 'dl', 'kv-grid');
        for (const sr of cr.subRows) {
          const tri =
            sr.localText !== undefined && sr.accountText !== undefined && sr.poolText !== undefined
              ? `Local ${sr.localText} · Account ${sr.accountText} · Pool ${sr.poolText}`
              : null;
          subDl.append(drwKvRow(doc, sr.label, sr.valueText, [tri, sr.detailText].filter(Boolean).join(' · ') || undefined));
        }
        card.append(subDl);
      }
      cSec.append(card);
    }
    sections.push(cSec);
  }

  if (bucket.guardrail) {
    const g = bucket.guardrail;
    const gSec = drwSec(doc, 'Shared-slot guardrail', { 'data-guardrail-slot': g.slotId });
    const flags = quotaDomEl(doc, 'div', 'flag-strip');
    const addFlag = (text: string, tone: 'neutral' | 'ok' | 'warn' | 'danger'): void => {
      flags.append(drwBadge(doc, text, { size: 'sm', tone, dot: tone !== 'neutral' }));
    };
    const enf = summarizeGuardrailEnforcement(bucket);
    const sd = bucket.slotDetail;
    addFlag(g.wouldTrigger ? 'Would trigger' : enf.state === 'ok' ? 'Within guardrail' : enf.label, g.wouldTrigger ? 'danger' : enf.tone);
    addFlag(
      g.endpointOverloaded ? (bucket.poolOverloadIdle ? 'Pool overloaded (0% yours)' : 'Pool overloaded') : 'Pool nominal',
      g.endpointOverloaded ? (bucket.poolOverloadIdle ? 'neutral' : 'warn') : 'neutral',
    );
    addFlag(g.volumeFloorMet ? 'Volume floor met' : 'Below volume floor', 'neutral');
    if (g.requireOverload) addFlag('Triggers on overload only', 'neutral');
    if (g.clampHours != null && g.clampHours > 0) addFlag(`Clamp ${formatNumber(g.clampHours, { maxDecimals: 1 })}h`, 'warn');
    if (enf.sourceStatus !== 'available') addFlag(`Source: ${enf.sourceLabel}`, enf.sourceTone);
    if (bucket.isStale) addFlag('Stale', 'warn');
    gSec.append(flags);

    if (sd?.statusDetail && enf.sourceStatus !== 'available') gSec.append(quotaDomEl(doc, 'p', 'subtitle', sd.statusDetail));

    const all5mStale = bucket.metrics5m.length > 0 && bucket.metrics5m.every((m) => m.state === 'stale');
    const hasSnapWinData =
      snap.windowId !== '5m' &&
      evaluateSlotMetrics(bucket, snap.windowId).some((ev) => ev.mineRate !== null || ev.poolRate !== null);
    const activeMetricWin: QuotaWindowId =
      host.metricWin ?? (bucket.metrics5m.length > 0 && !(all5mStale && hasSnapWinData) ? '5m' : snap.windowId);
    const mWrap = quotaDomEl(doc, 'div', 'metrics-subsec');
    mWrap.dataset['impStickySection'] = '1';
    const mHead = quotaDomEl(doc, 'div', 'plot-head');
    mHead.classList.add('imp-section-sticky-head');
    mHead.dataset['impStickyHead'] = '1';
    mHead.dataset['impStickyCollapsed'] = 'false';
    mHead.append(
      quotaDomEl(doc, 'h3', 'section-title', activeMetricWin === '5m' ? 'Metrics vs ceiling (5m)' : `Metrics vs ceiling (${activeMetricWin} avg)`),
    );
    const wTabs = drwWindowTabs(doc, bucket, activeMetricWin, (w) => { host.setMetricWin(w); host.rerender(); });
    if (wTabs) mHead.append(wTabs);
    if (activeMetricWin === '5m' && bucket.metrics5m.length > 0) {
      mWrap.append(mHead, drwMetrics5mList(doc, bucket));
      gSec.append(mWrap);
    } else {
      const list = quotaDomEl(doc, 'div', 'dim-list');
      for (const ev of evaluateSlotMetrics(bucket, activeMetricWin)) {
        const item = quotaDomEl(doc, 'div', 'dim-item');
        item.setAttribute('data-metric-id', ev.key);
        const head = quotaDomEl(doc, 'div', 'dim-head');
        const val = quotaDomEl(
          doc,
          'span',
          'dim-val',
          ev.pctOfLevel !== null ? `${ev.pctOfLevelText} of ceiling (${ev.shareText} / ${ev.levelText})` : MISSING_VALUE,
        );
        if (ev.tone === 'warn' || ev.tone === 'danger') val.dataset['tone'] = ev.tone;
        head.append(quotaDomEl(doc, 'span', 'dim-label', ev.label), val);
        item.append(head);
        if (ev.pctOfLevel !== null) {
          item.append(drwMeter(doc, ev.pctOfLevel, `${ev.label} utilization of ceiling`, { thresholds: true }));
        }
        const parts: string[] = [];
        if (ev.rateText !== MISSING_VALUE) parts.push(`You / Pool: ${ev.rateText}`);
        if (ev.ceilingText !== MISSING_VALUE) parts.push(`Ceiling: ${ev.ceilingText}${ev.floorDominates ? ' (floor)' : ''}`);
        item.append(quotaDomEl(doc, 'div', 'dim-sub', parts.join(' · ') || 'Not available'));
        list.append(item);
      }
      mWrap.append(mHead, list);
      gSec.append(mWrap);
    }

    const pDl = quotaDomEl(doc, 'dl', 'kv-grid');
    if (enf.allowedLevelText !== MISSING_VALUE) pDl.append(drwKvRow(doc, 'Allowed level', `${enf.allowedLevelText} of pool`));
    if (sd?.bounds) {
      const b = sd.bounds;
      const floors = (
        [
          ['QPS', b.perMetric.qps?.minFloor],
          ['In', b.perMetric.input_tps?.minFloor],
          ['Out', b.perMetric.output_tps?.minFloor],
        ] as const
      )
        .filter(([, v]) => (v ?? 0) > 0)
        .map(([lbl, v]) => `${lbl} ≥ ${formatSI(v!)}/s`);
      if (floors.length > 0) pDl.append(drwKvRow(doc, 'Minimum floors', floors.join(' · ')));
      if (b.minUserRequestsInWindow != null && b.minUserRequestsInWindow > 0) {
        const cur = sd.mineRequests5m != null ? ` (${formatNumber(sd.mineRequests5m)} in 5m)` : '';
        pDl.append(drwKvRow(doc, 'Volume floor', `≥ ${formatNumber(b.minUserRequestsInWindow)} req${cur}`));
      }
      if (b.overloadErrorRateThreshold != null) {
        const cur = sd.overloadErrorRate != null ? ` · now ${formatPercent(sd.overloadErrorRate, { maxDecimals: 1 })}` : '';
        pDl.append(drwKvRow(doc, 'Overload gate', `≥ ${formatPercent(b.overloadErrorRateThreshold, { maxDecimals: 0 })} err${cur}`));
      }
    }
    if (sd?.frequency24h) {
      const fq = sd.frequency24h;
      pDl.append(
        drwKvRow(
          doc,
          '24h windows',
          `${formatNumber(fq.trippedWindows)}/${formatNumber(fq.windowCount)} tripped · ${formatNumber(fq.overloadedWindows)} overloaded`,
        ),
      );
    }
    if (enf.sourceProvenance) pDl.append(drwKvRow(doc, 'Telemetry sources', `${enf.sourceLabel} · ${enf.sourceProvenance}`));
    if (sd?.endpoint) pDl.append(drwKvRow(doc, 'Endpoint', sd.endpoint));
    if (sd?.backingModel) {
      pDl.append(drwKvRow(doc, 'Underlying model', sd.backingModelDetail ? `${sd.backingModel} · ${sd.backingModelDetail}` : sd.backingModel));
    }
    if (sd?.backingHardware) {
      pDl.append(drwKvRow(doc, 'Hardware', sd.backingHardwareDetail ? `${sd.backingHardware} · ${sd.backingHardwareDetail}` : sd.backingHardware));
    }
    if (sd?.backingRecipe) pDl.append(drwKvRow(doc, 'Serving target', sd.backingRecipe));
    if (sd?.quotaPolicy) pDl.append(drwKvRow(doc, 'Quota policy', sd.quotaPolicy));
    if (sd?.denyReasons && sd.denyReasons.length > 0) pDl.append(drwKvRow(doc, 'Deny reasons', sd.denyReasons.join(', ')));
    if (pDl.childElementCount > 0) gSec.append(pDl);

    const dCap = resolveSlotCapacity(bucket, host.metricWin ?? snap.windowId);
    const dAtt = sd?.agentAttachments;
    if (g.health || dCap || dAtt) {
      const hDl = quotaDomEl(doc, 'dl', 'kv-grid');
      if (g.health?.cacheHitPct != null) hDl.append(drwKvRow(doc, 'Cache hit rate', formatPercent(g.health.cacheHitPct / 100, { decimals: 1 })));
      if (g.health?.ttftP50Ms != null) hDl.append(drwKvRow(doc, 'TTFT p50', `${formatNumber(Math.round(g.health.ttftP50Ms))} ms`));
      if (dCap) {
        const r = drwKvRow(doc, 'Decode slots', `${dCap.countsText} (${dCap.pctText})`);
        r.title = dCap.tooltip;
        hDl.append(r);
      }
      if (dAtt) {
        const bd = dAtt.bySource.map((s) => `${s.source} ${formatNumber(s.attached)} (${formatNumber(s.active10m)} active)`).join(' · ');
        const sum = `${formatNumber(dAtt.attachedTotal)} attached · ${formatNumber(dAtt.active10mTotal)} active (10m)`;
        hDl.append(drwKvRow(doc, 'Attached agents', bd ? `${sum} — ${bd}` : sum));
      }
      if (g.health?.decodeUtilPct != null) hDl.append(drwKvRow(doc, 'Decode utilization', formatPercent(g.health.decodeUtilPct / 100, { decimals: 1 })));
      if (hDl.childElementCount > 0) gSec.append(hDl);
    }

    if (g.windows) {
      const winEntries = DRW_WIN_META.flatMap((wm) => {
        const w = g.windows?.[wm.key];
        return w ? [{ ...wm, data: w }] : [];
      });
      if (winEntries.length > 0) {
        const table = quotaDomEl(doc, 'table', 'window-table');
        const thead = doc.createElement('thead');
        const hr = doc.createElement('tr');
        for (const col of ['Window', 'You / Pool req', 'You / Pool tok', 'Share']) {
          const th = quotaDomEl(doc, 'th', undefined, col);
          th.scope = 'col';
          hr.append(th);
        }
        thead.append(hr);
        const tbody = doc.createElement('tbody');
        for (const { label, data } of winEntries) {
          const tr = doc.createElement('tr');
          const myTok = data.mineTokensIn + data.mineTokensOut + (data.mineTokensThought ?? 0);
          const poolTok = data.poolTokensIn + data.poolTokensOut + (data.poolTokensThought ?? 0);
          const sharePct =
            data.tokenSharePct ??
            data.requestSharePct ??
            (poolTok > 0 ? (myTok / poolTok) * 100 : data.poolRequests > 0 ? (data.mineRequests / data.poolRequests) * 100 : null);
          for (const c of [
            data.observedHours != null && data.totalHours != null ? `${label} (${data.observedHours}/${data.totalHours}h)` : label,
            `${formatSI(data.mineRequests)} / ${formatSI(data.poolRequests)}`,
            `${formatSI(myTok)} / ${formatSI(poolTok)}`,
            sharePct !== null ? formatPercent(sharePct / 100, { decimals: 1 }) : MISSING_VALUE,
          ]) {
            tr.append(quotaDomEl(doc, 'td', undefined, c));
          }
          tbody.append(tr);
        }
        table.append(thead, tbody);
        const tableWrap = quotaDomEl(doc, 'div', 'window-table-scroll');
        tableWrap.append(table);
        gSec.append(tableWrap);
      }
    }
    sections.push(gSec);
  } else if (bucket.metrics5m.length > 0) {
    const mSec = drwSec(doc, 'Trailing 5m metrics', { 'data-metrics-5m': bucket.bucketKey });
    mSec.append(drwMetrics5mList(doc, bucket));
    sections.push(mSec);
  }

  const hasSlotSeries = Boolean(
    bucket.guardrail?.series24h?.length || bucket.slotDetail?.series5m.length || bucket.slotDetail?.series1h.length,
  );
  const plotSpec = buildQuotaPlotSpec(snap, [bucket], {
    metric: hasSlotSeries ? 'guardrail' : 'remaining',
    dim: host.dim,
    focusBucketKey: bucket.bucketKey,
  });
  if (plotSpec) {
    const pSec = quotaDomEl(doc, 'section', 'section');
    pSec.dataset['impStickySection'] = '1';
    const pHead = quotaDomEl(doc, 'div', 'plot-head');
    pHead.classList.add('imp-section-sticky-head');
    pHead.dataset['impStickyHead'] = '1';
    pHead.dataset['impStickyCollapsed'] = 'false';
    pHead.append(quotaDomEl(doc, 'h3', 'section-title', plotSpec.title));

    if (plotSpec.metric === 'guardrail' || plotSpec.metric === 'pool') {
      const dims = plotSpec.availableDims && plotSpec.availableDims.length > 0
        ? plotSpec.availableDims
        : (['qps', 'input_tps', 'output_tps'] as readonly SlotPlotDimKey[]);
      const tabs = doc.createElement('imp-tabs') as ImpTabs;
      tabs.variant = 'pill';
      tabs.tabs = dims.map((id) => ({ id, label: SLOT_PLOT_DIM_META[id].shortLabel }));
      tabs.value = plotSpec.dim ?? host.dim;
      tabs.setAttribute('aria-label', 'Guardrail dimension');
      tabs.addEventListener('imp-change', (ev) => {
        const val = (ev as CustomEvent<TabsChangeDetail>).detail.value as SlotPlotDimKey;
        if ((SLOT_PLOT_DIM_KEYS as readonly string[]).includes(val)) {
          host.setDim(val);
          host.rerender();
        }
      });
      pHead.append(tabs);
    }

    const plot = doc.createElement('imp-plot') as ImpPlot;
    plot.setAttribute('data-part', 'drawer-plot');
    plot.setProps({
      marks: plotSpec.marks,
      x: plotSpec.x,
      y: plotSpec.y,
      legend: plotSpec.marks.length > 1,
      title: plotSpec.title,
    });
    pSec.append(pHead, plot);
    sections.push(pSec);
  }

  if (bucket.models.length > 0) {
    const mSec = drwSec(doc, `Member models (${formatNumber(bucket.models.length)})`);
    const list = quotaDomEl(doc, 'div', 'model-list');
    for (const m of bucket.models) list.append(drwModelCard(host, m, snap.defaultModel));
    mSec.append(list);
    sections.push(mSec);
  }

  if (bucket.sourceLinks.length > 0) {
    const lSec = drwSec(doc, 'Sources');
    const links = quotaDomEl(doc, 'div', 'source-links');
    for (const link of bucket.sourceLinks) {
      const safeHref = sanitizeHttpUrl(link.url);
      if (!safeHref) continue;
      const a = quotaDomEl(doc, 'a', 'source-link');
      a.href = safeHref;
      a.target = '_blank';
      a.rel = 'noopener noreferrer';
      a.append(quotaDomEl(doc, 'span', undefined, link.label), drwIcon(doc, 'external-link'));
      links.append(a);
    }
    if (links.childElementCount > 0) {
      lSec.append(links);
      sections.push(lSec);
    }
  }

  body.replaceChildren(...sections);
  if (savedScrollTop > 0 && host.scrollEl) host.scrollEl.scrollTop = savedScrollTop;
}
