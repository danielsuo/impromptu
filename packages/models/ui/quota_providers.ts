// Lazy-loaded vendor-neutral ProviderQuotaReport v1 parser, projector, and renderer.
// Dynamically imported by quota.ts only when a snapshot carries `meta.provider_quota` so the
// `models` plugin static entry closure stays under its perf-ratchet ceiling.

import type { ImpBadge } from '@imp/components/badge';
import type { ImpMeter } from '@imp/components/meter';
import type { PageSearchItem } from '@imp/components/omnibox_search';
import { MISSING_VALUE, formatDate } from '@imp/core/format';
import {
  formatAgeText,
  formatShortDuration,
  isRecord,
  quotaDomEl,
  sanitizeHttpUrl,
} from './quota_model.js';
import type { ProjectedBucket, QuotaSnapshot } from './quota_model.js';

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
    const bucketKeys: string[] = [];
    const byBucketId = new Map<string, ProviderQuotaBucket>();

    for (const { bucket, report } of entries) {
      bucketKeys.push(bucket.bucketKey);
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

/** Filters projected provider quota cards by free text or `provider:` / `status:` tokens. */
export function filterProviderQuotaCards(
  cards: readonly ProjectedProviderQuotaCard[],
  rawQuery: string,
): readonly ProjectedProviderQuotaCard[] {
  const q = rawQuery.trim().toLowerCase();
  if (!q) return cards;
  const tokens = q.split(/\s+/).filter(Boolean);
  return frz(
    cards.filter((card) => {
      const hay = [
        card.providerId,
        card.displayName,
        card.planLabel ?? '',
        card.authLabel ?? '',
        card.status,
        card.badgeText ?? '',
        card.statusMessage ?? '',
        ...card.buckets.flatMap((b) => [b.label, b.group ?? '', b.windowLabel ?? '', b.quotedValue, b.unit ?? '']),
      ]
        .join(' ')
        .toLowerCase();
      return tokens.every((tok) => {
        if (tok.startsWith('provider:')) {
          const want = tok.slice('provider:'.length);
          return card.providerId.toLowerCase().includes(want) || card.displayName.toLowerCase().includes(want);
        }
        if (tok.startsWith('status:')) {
          const want = tok.slice('status:'.length);
          return card.status.includes(want) || (card.isStale && want === 'stale');
        }
        return hay.includes(tok.startsWith('#') ? tok.slice(1) : tok);
      });
    }),
  );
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
          val.textContent = b.quotedValue;
          valWrap.append(val);
          if (b.quotedDetail) {
            const det = quotaDomEl(doc, 'span', 'provider-bucket-detail');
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

/** Projects, filters, and renders/patches `[data-part="provider-panel-wrap"]` in one call. */
export function sync(
  wrap: HTMLElement,
  snap: QuotaSnapshot,
  query: string,
  hasSlots: boolean,
): readonly [number, number] {
  const all = projectProviderQuotaCards(snap);
  const cards = filterProviderQuotaCards(all, query);
  if (cards.length === 0) {
    wrap.hidden = true;
    wrapSigs.delete(wrap);
    if (wrap.childElementCount) wrap.replaceChildren();
    return [all.length, 0];
  }
  wrap.hidden = false;
  const meta = providerQuotaSignature(cards);
  const sig = `${hasSlots ? '1' : '0'}|${meta.sig}`;
  if (sig === wrapSigs.get(wrap) && wrap.childElementCount > 0) {
    patchProviderQuotaAges(wrap, meta);
  } else {
    wrapSigs.set(wrap, sig);
    wrap.replaceChildren(
      renderProviderQuotaPanel(wrap.ownerDocument, cards, { showHeading: hasSlots }),
    );
  }
  return [all.length, cards.length];
}

/** Builds omnibox page-search entries for visible provider quota cards. */
export function search(
  snap: QuotaSnapshot,
  wrap: HTMLElement | null,
): PageSearchItem[] {
  return projectProviderQuotaCards(snap).map((c) => ({
    id: `quota:provider:${c.providerId}`,
    label: c.displayName,
    description: [c.planLabel, c.authLabel, c.freshnessText].filter(Boolean).join(' · '),
    category: 'Quota',
    icon: 'gauge',
    badge: 'Provider',
    keywords: [c.providerId, c.status, ...c.buckets.map((b) => b.label)],
    onSelect: () => {
      if (!wrap) return;
      for (const el of wrap.querySelectorAll<HTMLElement>('[data-part="provider-card"]')) {
        if (el.dataset['providerId'] === c.providerId) {
          el.scrollIntoView({ block: 'nearest' });
          el.focus({ preventScroll: true });
          break;
        }
      }
    },
  }));
}
