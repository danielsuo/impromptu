// plugins/flywheel/ui/flywheel_glance_render.ts — Pure synchronous 0-token `imp.view@1`
// glanceable summary projection, `redact_locked` privacy enforcement, and DOM renderer for
// `flywheel.dashboard` (`display_modes = ["inline", "glance"]`, `size_slots = ["sm", "md"]`,
// `offline = "snapshot"`, `specs/flywheel.md` M3.3; `specs/blocks.md`).
// Enforced by `verifiers/doctor.sh` (`*_render.ts`): zero network/storage I/O, zero raw-HTML wipes,
// zero timers/frame scheduling, and zero forced sync layout reads. Zero cross-plugin imports.

import { formatNumber } from '@imp/core/format';
import type { FlywheelConnectionState } from './flywheel_offline.js';
import {
  type FlywheelAttentionKind,
  type FlywheelDashboardData,
  type FlywheelVerdictState,
  type FlywheelWindowId,
  attentionDrawerTarget,
  formatMobileVerdictLabel,
  resolveFlywheelVerdict,
  serializeFlywheelDrawerTarget,
} from './flywheel_render.js';

export const FLYWHEEL_GLANCE_PARADIGM = 'imp.view@1' as const;
export const FLYWHEEL_GLANCE_BLOCK_KIND = 'flywheel.dashboard' as const;
export const FLYWHEEL_GLANCE_SPEC_ID = 'flywheel-dashboard-glance' as const;
export const FLYWHEEL_GLANCE_SPEC_REF = 'ui/glance.view.json' as const;
export const FLYWHEEL_GLANCE_OFFLINE_MODE = 'snapshot' as const;
export const FLYWHEEL_GLANCE_PRIVACY_REDACTED = 'redact_locked' as const;
export const FLYWHEEL_GLANCE_REDACTED_LABEL = 'Unlock to view item' as const;
export const FLYWHEEL_GLANCE_REDACTED_SUMMARY = 'Unlock to view items' as const;
export const FLYWHEEL_GLANCE_MAX_ITEMS_MD = 3;
export const IMP_FLYWHEEL_GLANCE_TAG = 'imp-flywheel-glance' as const;

export type FlywheelGlanceDisplayMode = 'inline' | 'glance';
export type FlywheelGlanceSizeSlot = 'sm' | 'md';
export type FlywheelGlancePrivacy = 'public' | 'redact_locked';
export type FlywheelGlanceTone = 'ok' | 'warn' | 'danger' | 'accent' | 'neutral';

export const FLYWHEEL_GLANCE_DISPLAY_MODES: readonly FlywheelGlanceDisplayMode[] = Object.freeze([
  'inline',
  'glance',
]);
export const FLYWHEEL_GLANCE_SIZE_SLOTS: readonly FlywheelGlanceSizeSlot[] = Object.freeze([
  'sm',
  'md',
]);

export interface FlywheelGlanceAtom {
  readonly id: string;
  readonly label: string;
  readonly value: string;
  readonly privacy: FlywheelGlancePrivacy;
  readonly redacted: boolean;
  readonly tone?: FlywheelGlanceTone;
}

export interface FlywheelGlanceItem {
  readonly privacy: 'redact_locked';
  readonly redacted: boolean;
  readonly kind: FlywheelAttentionKind;
  readonly severity: 'blocking' | 'action_needed';
  readonly title: string;
  readonly focus: string | null;
  readonly deepLink: string;
}

export interface FlywheelGlanceSummary {
  readonly paradigm: typeof FLYWHEEL_GLANCE_PARADIGM;
  readonly blockKind: typeof FLYWHEEL_GLANCE_BLOCK_KIND;
  readonly specRef: typeof FLYWHEEL_GLANCE_SPEC_REF;
  readonly displayMode: FlywheelGlanceDisplayMode;
  readonly sizeSlot: FlywheelGlanceSizeSlot;
  readonly offline: typeof FLYWHEEL_GLANCE_OFFLINE_MODE;
  readonly locked: boolean;
  readonly verdict: FlywheelVerdictState;
  readonly verdictHeadline: string;
  readonly verdictTone: FlywheelGlanceTone;
  readonly needs_you_count: number;
  readonly in_flight: number;
  /** Landed count for `landed_window` (falls back to `summary.landed_in_window` when `opts.landed24h` is omitted). */
  readonly landed_24h: number;
  readonly landed_window: FlywheelWindowId;
  readonly breaker_state: string;
  readonly breaker_label: string;
  readonly live_promoted_rev: number | null;
  readonly connection: FlywheelConnectionState;
  readonly cachedAtMs: number | null;
  readonly deepLink: string;
  readonly atoms: readonly FlywheelGlanceAtom[];
  readonly items: readonly FlywheelGlanceItem[];
}

export interface FlywheelGlanceOptions {
  readonly displayMode?: FlywheelGlanceDisplayMode;
  readonly sizeSlot?: FlywheelGlanceSizeSlot;
  readonly locked?: boolean;
  readonly connection?: FlywheelConnectionState;
  readonly cachedAtMs?: number | null;
  readonly landed24h?: number;
}

export interface FlywheelGlanceViewSpecAtom {
  readonly kind: 'text';
  readonly id: string;
  readonly variant: 'heading' | 'body' | 'muted';
  readonly title: string;
  readonly template: string;
}

export interface FlywheelGlanceViewSpec {
  readonly v: 1;
  readonly id: typeof FLYWHEEL_GLANCE_SPEC_ID;
  readonly title: string;
  readonly layout: 'stack';
  readonly params: Readonly<
    Record<string, { readonly type: 'string' | 'number' | 'boolean'; readonly default: string | number | boolean }>
  >;
  readonly capabilities: readonly ['ui.read', 'state.read:flywheel'];
  readonly atoms: readonly FlywheelGlanceViewSpecAtom[];
}

const KIND_LABELS: Readonly<Record<FlywheelAttentionKind, string>> = Object.freeze({
  breaker: 'Breaker',
  train: 'Train',
  parked: 'Parked',
  triage: 'Triage',
  stranded: 'Blocked',
  gate: 'Decision',
});

function safeCount(v: number | null | undefined): number {
  return typeof v === 'number' && Number.isFinite(v) && v > 0 ? Math.trunc(v) : 0;
}

function formatAge(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1_000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h`;
  return `${Math.floor(h / 24)}d`;
}

function canonicalBreaker(
  cb: NonNullable<FlywheelDashboardData['lane_health']>['circuit_breaker'] | undefined,
  locked: boolean,
): { readonly state: string; readonly label: string; readonly tone: FlywheelGlanceTone } {
  const rawState = typeof cb?.state === 'string' && cb.state.trim() ? cb.state.trim() : 'ok';
  if (cb?.circuit_open || rawState === 'open' || rawState === 'tripped') {
    return { state: 'open', label: locked ? 'Open' : (cb?.label?.trim() || 'Open'), tone: 'danger' };
  }
  if (cb?.external_pause_active || rawState === 'paused') {
    return { state: 'paused', label: locked ? 'Paused' : (cb?.label?.trim() || 'Paused'), tone: 'warn' };
  }
  const parked = safeCount(cb?.parked_count);
  if (parked > 0 || rawState === 'parked' || rawState === 'degraded') {
    const safeLabel = parked > 0 ? `${parked} parked` : 'Parked';
    return {
      state: locked ? 'parked' : rawState,
      label: locked ? safeLabel : (cb?.label?.trim() || safeLabel),
      tone: 'warn',
    };
  }
  return { state: 'ok', label: locked ? 'OK' : (cb?.label?.trim() || 'OK'), tone: 'ok' };
}

/** Builds a canonical `/?view=flywheel` deep link (with optional `focus=` drawer/sheet target). */
export function buildFlywheelDeepLink(focus?: string | null): string {
  const clean = typeof focus === 'string' ? focus.trim() : '';
  if (!clean) return '/?view=flywheel';
  return `/?view=flywheel&focus=${encodeURIComponent(clean)}`;
}

/**
 * Projects a deterministic, 0-token glanceable summary from a `FlywheelDashboardData` snapshot.
 * When `locked` is true, every `redact_locked` attention item strips its title, detail, and
 * target IDs/focus deep-link, and `verdictHeadline` / `breaker_label` fall back to count-only
 * canonical strings so zero sensitive text can leak on a locked surface.
 */
export function projectFlywheelGlanceSummary(
  data: FlywheelDashboardData,
  opts?: FlywheelGlanceOptions,
): FlywheelGlanceSummary {
  const displayMode: FlywheelGlanceDisplayMode = opts?.displayMode === 'inline' ? 'inline' : 'glance';
  const sizeSlot: FlywheelGlanceSizeSlot = opts?.sizeSlot === 'md' ? 'md' : 'sm';
  const locked = opts?.locked === true;
  const connection: FlywheelConnectionState = opts?.connection ?? 'live';
  const cachedAtMs =
    typeof opts?.cachedAtMs === 'number' && Number.isFinite(opts.cachedAtMs)
      ? opts.cachedAtMs
      : null;

  const verdict = resolveFlywheelVerdict(data);
  const rawTone: FlywheelGlanceTone =
    verdict.state === 'needs_you'
      ? verdict.blocking_count > 0 || verdict.severity === 'blocking'
        ? 'danger'
        : 'warn'
      : verdict.state === 'swarm_working'
        ? 'accent'
        : 'ok';
  // Never display a green `ok` live dot on offline/cached data (`specs/flywheel.md`).
  const verdictTone: FlywheelGlanceTone =
    connection !== 'live' && rawTone === 'ok' ? 'neutral' : rawTone;
  const verdictHeadline = locked ? formatMobileVerdictLabel(verdict) : verdict.headline;

  const s = data.summary;
  const needsYou = safeCount(verdict.needs_you_count);
  const inFlight =
    s.in_flight !== undefined ? safeCount(s.in_flight) : safeCount(s.working) + safeCount(s.in_review);
  const landed24h =
    typeof opts?.landed24h === 'number' ? safeCount(opts.landed24h) : safeCount(s.landed_in_window);
  const landedWindow: FlywheelWindowId =
    typeof opts?.landed24h === 'number' ? '24h' : data.window;
  const breaker = canonicalBreaker(data.lane_health?.circuit_breaker, locked);
  const rawRev =
    verdict.live_promoted_rev ??
    s.live_promoted_rev ??
    data.lane_health?.promote_lane?.live_promoted_rev ??
    null;
  const liveRev = typeof rawRev === 'number' && Number.isFinite(rawRev) && rawRev > 0
    ? Math.trunc(rawRev)
    : null;
  const revLabel = liveRev !== null ? `@${liveRev}` : '—';

  const rawItems = sizeSlot === 'md' ? (data.attention_items ?? []).slice(0, FLYWHEEL_GLANCE_MAX_ITEMS_MD) : [];
  const items: FlywheelGlanceItem[] = rawItems.map((it) => {
    const focus = locked ? null : (serializeFlywheelDrawerTarget(attentionDrawerTarget(it)) || null);
    return Object.freeze({
      privacy: FLYWHEEL_GLANCE_PRIVACY_REDACTED,
      redacted: locked,
      kind: it.kind,
      severity: it.severity,
      title: locked ? FLYWHEEL_GLANCE_REDACTED_LABEL : it.title,
      focus,
      deepLink: buildFlywheelDeepLink(focus),
    });
  });

  const atoms: FlywheelGlanceAtom[] = [
    Object.freeze({
      id: 'verdict',
      label: 'Verdict',
      value: verdictHeadline,
      privacy: 'public',
      redacted: false,
      tone: verdictTone,
    }),
    Object.freeze({
      id: 'needs_you_count',
      label: 'Needs you',
      value: formatNumber(needsYou),
      privacy: 'public',
      redacted: false,
      tone: needsYou > 0 ? (verdict.blocking_count > 0 ? 'danger' : 'warn') : 'neutral',
    }),
    Object.freeze({
      id: 'in_flight',
      label: 'In flight',
      value: formatNumber(inFlight),
      privacy: 'public',
      redacted: false,
      tone: inFlight > 0 ? 'accent' : 'neutral',
    }),
    Object.freeze({
      id: 'breaker_state',
      label: 'Breaker',
      value: breaker.label,
      privacy: 'public',
      redacted: false,
      tone: connection !== 'live' && breaker.tone === 'ok' ? 'neutral' : breaker.tone,
    }),
  ];

  if (sizeSlot === 'md') {
    atoms.push(
      Object.freeze({
        id: 'landed_24h',
        label: landedWindow === '24h' ? 'Landed 24h' : `Landed ${landedWindow}`,
        value: formatNumber(landed24h),
        privacy: 'public',
        redacted: false,
        tone: 'neutral',
      }),
      Object.freeze({
        id: 'live_promoted_rev',
        label: 'Promoted',
        value: revLabel,
        privacy: 'public',
        redacted: false,
        tone: 'neutral',
      }),
    );
    for (let i = 0; i < items.length; i += 1) {
      const it = items[i]!;
      atoms.push(
        Object.freeze({
          id: `attention_item_${i}`,
          label: KIND_LABELS[it.kind] ?? 'Item',
          value: it.title,
          privacy: FLYWHEEL_GLANCE_PRIVACY_REDACTED,
          redacted: it.redacted,
          tone: it.severity === 'blocking' ? 'danger' : 'warn',
        }),
      );
    }
  }

  return Object.freeze({
    paradigm: FLYWHEEL_GLANCE_PARADIGM,
    blockKind: FLYWHEEL_GLANCE_BLOCK_KIND,
    specRef: FLYWHEEL_GLANCE_SPEC_REF,
    displayMode,
    sizeSlot,
    offline: FLYWHEEL_GLANCE_OFFLINE_MODE,
    locked,
    verdict: verdict.state,
    verdictHeadline,
    verdictTone,
    needs_you_count: needsYou,
    in_flight: inFlight,
    landed_24h: landed24h,
    landed_window: landedWindow,
    breaker_state: breaker.state,
    breaker_label: breaker.label,
    live_promoted_rev: liveRev,
    connection,
    cachedAtMs,
    deepLink: buildFlywheelDeepLink(null),
    atoms: Object.freeze(atoms),
    items: Object.freeze(items),
  });
}

function stripTemplateBraces(text: string): string {
  return text.replace(/[\u0000-\u001f\u007f]/g, ' ').replaceAll('{', '(').replaceAll('}', ')').trim();
}

/**
 * Emits a strictly valid `imp.view@1` `ViewSpec` document matching `ui/glance.view.json`
 * (zero unknown fields, zero item-title leakage when `summary.locked` is true).
 */
export function buildFlywheelGlanceViewSpec(
  summary: FlywheelGlanceSummary,
): FlywheelGlanceViewSpec {
  const revLabel = summary.live_promoted_rev !== null ? `@${summary.live_promoted_rev}` : '—';
  const headline = stripTemplateBraces(summary.verdictHeadline).slice(0, 240) || 'Flywheel';
  const breakerLabel = stripTemplateBraces(summary.breaker_label).slice(0, 240) || 'OK';
  const attentionSummary =
    summary.needs_you_count === 0
      ? 'No items need attention'
      : summary.locked
        ? `${summary.needs_you_count} ${summary.needs_you_count === 1 ? 'item' : 'items'} — ${FLYWHEEL_GLANCE_REDACTED_SUMMARY}`
        : summary.items.length > 0
          ? summary.items.map((it) => stripTemplateBraces(it.title)).join(' · ').slice(0, 240)
          : `${summary.needs_you_count} needing attention`;

  const atoms: FlywheelGlanceViewSpecAtom[] = [
    {
      kind: 'text',
      id: 'verdict',
      variant: 'heading',
      title: 'Flywheel status',
      template: `${headline} · ${summary.needs_you_count} need you · ${summary.in_flight} in flight`,
    },
    {
      kind: 'text',
      id: 'needs_you_count',
      variant: 'body',
      title: 'Needs you',
      template: `${summary.needs_you_count} needing attention`,
    },
    {
      kind: 'text',
      id: 'in_flight',
      variant: 'body',
      title: 'In flight',
      template: `${summary.in_flight} in flight`,
    },
    {
      kind: 'text',
      id: 'breaker_state',
      variant: 'muted',
      title: 'Breaker',
      template: `Breaker: ${breakerLabel}`,
    },
  ];
  if (summary.sizeSlot === 'md') {
    atoms.push(
      {
        kind: 'text',
        id: 'landed_24h',
        variant: 'body',
        title: summary.landed_window === '24h' ? 'Landed (24h)' : `Landed (${summary.landed_window})`,
        template: `${summary.landed_24h} landed in ${summary.landed_window}`,
      },
      {
        kind: 'text',
        id: 'live_promoted_rev',
        variant: 'muted',
        title: 'Promoted revision',
        template: `Promoted: ${revLabel}`,
      },
      {
        kind: 'text',
        id: 'attention_items',
        variant: 'muted',
        title: 'Attention items',
        template: attentionSummary,
      },
    );
  }

  return Object.freeze({
    v: 1,
    id: FLYWHEEL_GLANCE_SPEC_ID,
    title: 'Flywheel',
    layout: 'stack',
    params: Object.freeze<FlywheelGlanceViewSpec['params']>({
      verdict: { type: 'string', default: headline },
      needs_you_count: { type: 'number', default: summary.needs_you_count },
      in_flight: { type: 'number', default: summary.in_flight },
      landed_24h: { type: 'number', default: summary.landed_24h },
      breaker_state: { type: 'string', default: breakerLabel },
      live_promoted_rev: { type: 'string', default: revLabel },
      attention_summary: { type: 'string', default: attentionSummary },
      item_title_privacy: { type: 'string', default: FLYWHEEL_GLANCE_PRIVACY_REDACTED },
      locked: { type: 'boolean', default: summary.locked },
      size_slot: { type: 'string', default: summary.sizeSlot },
    }),
    capabilities: Object.freeze(['ui.read', 'state.read:flywheel'] as const),
    atoms: Object.freeze(atoms),
  });
}

function gEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  className?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const node = doc.createElement(tag);
  if (className) node.className = className;
  if (text !== undefined) node.textContent = text;
  return node;
}

/** Renders a `FlywheelGlanceSummary` card synchronously using pure `textContent` DOM nodes. */
export function renderFlywheelGlance(
  root: HTMLElement,
  summary: FlywheelGlanceSummary,
  opts?: { readonly onNavigate?: (url: string) => void; readonly nowMs?: number },
): void {
  const doc = root.ownerDocument;
  const card = gEl(doc, 'section', 'fw-glance');
  card.dataset['paradigm'] = summary.paradigm;
  card.dataset['blockKind'] = summary.blockKind;
  card.dataset['displayMode'] = summary.displayMode;
  card.dataset['sizeSlot'] = summary.sizeSlot;
  card.dataset['offlineMode'] = summary.offline;
  card.dataset['locked'] = summary.locked ? 'true' : 'false';
  card.dataset['verdict'] = summary.verdict;
  card.dataset['connection'] = summary.connection;
  card.setAttribute('aria-label', `Flywheel: ${summary.verdictHeadline}`);

  const head = gEl(doc, 'div', 'fw-glance-head');
  const titleLink = gEl(doc, 'a', 'fw-glance-title');
  titleLink.href = summary.deepLink;
  titleLink.dataset['glanceLink'] = 'root';
  if (opts?.onNavigate) {
    const nav = opts.onNavigate;
    titleLink.addEventListener('click', (ev) => {
      ev.preventDefault();
      nav(summary.deepLink);
    });
  }
  const dot = gEl(doc, 'span', 'fw-verdict-dot');
  dot.dataset['tone'] = summary.verdictTone;
  dot.setAttribute('aria-hidden', 'true');
  const headline = gEl(doc, 'span', 'fw-glance-headline', summary.verdictHeadline);
  headline.dataset['atom'] = 'verdict';
  headline.dataset['privacy'] = 'public';
  titleLink.append(dot, headline);
  head.append(titleLink);

  const nowMs = typeof opts?.nowMs === 'number' ? opts.nowMs : Date.now();
  const ageSuffix =
    summary.cachedAtMs !== null ? ` · cached ${formatAge(nowMs - summary.cachedAtMs)} ago` : '';
  const statusText =
    summary.connection === 'offline'
      ? `Offline${ageSuffix}`
      : summary.connection === 'reconnecting'
        ? `Reconnecting${ageSuffix}`
        : summary.live_promoted_rev !== null && summary.sizeSlot === 'sm'
          ? `@${summary.live_promoted_rev}`
          : 'Live';
  const statusChip = gEl(doc, 'span', 'fw-sync-chip fw-glance-status', statusText);
  statusChip.dataset['tone'] = summary.connection === 'live' ? 'ok' : 'warn';
  head.append(statusChip);
  card.append(head);

  const grid = gEl(doc, 'dl', 'fw-glance-metrics');
  for (const atom of summary.atoms) {
    if (atom.id === 'verdict' || atom.privacy === FLYWHEEL_GLANCE_PRIVACY_REDACTED) continue;
    const cell = gEl(doc, 'div', 'fw-glance-metric');
    cell.dataset['atom'] = atom.id;
    cell.dataset['privacy'] = atom.privacy;
    if (atom.tone) cell.dataset['tone'] = atom.tone;
    const dt = gEl(doc, 'dt', 'fw-glance-label', atom.label);
    const dd = gEl(doc, 'dd', 'fw-glance-value', atom.value);
    cell.append(dt, dd);
    grid.append(cell);
  }
  card.append(grid);

  if (summary.sizeSlot === 'md' && summary.items.length > 0) {
    const list = gEl(doc, 'ul', 'fw-glance-items');
    list.setAttribute('aria-label', summary.locked ? 'Attention items (locked)' : 'Attention items');
    for (const it of summary.items) {
      const li = gEl(doc, 'li', 'fw-glance-item');
      li.dataset['privacy'] = it.privacy;
      li.dataset['redacted'] = it.redacted ? 'true' : 'false';
      li.dataset['kind'] = it.kind;
      li.dataset['severity'] = it.severity;
      const badge = gEl(doc, 'span', 'fw-glance-item-kind', KIND_LABELS[it.kind] ?? 'Item');
      badge.dataset['tone'] = it.severity === 'blocking' ? 'danger' : 'warn';
      if (it.redacted) {
        const placeholder = gEl(doc, 'span', 'fw-glance-item-title', FLYWHEEL_GLANCE_REDACTED_LABEL);
        placeholder.dataset['redacted'] = 'true';
        li.append(badge, placeholder);
      } else {
        const link = gEl(doc, 'a', 'fw-glance-item-title', it.title);
        link.href = it.deepLink;
        if (it.focus) link.dataset['focus'] = it.focus;
        if (opts?.onNavigate) {
          const nav = opts.onNavigate;
          link.addEventListener('click', (ev) => {
            ev.preventDefault();
            nav(it.deepLink);
          });
        }
        li.append(badge, link);
      }
      list.append(li);
    }
    card.append(list);
  }

  root.replaceChildren(card);
}

/** Lightweight custom element hosting the 0-token `imp.view@1` Flywheel glanceable card. */
export class ImpFlywheelGlance extends HTMLElement {
  private _summary: FlywheelGlanceSummary | null = null;
  private _onNavigate: ((url: string) => void) | undefined;
  private _nowMs: number | undefined;

  setSummary(
    summary: FlywheelGlanceSummary,
    opts?: { readonly onNavigate?: (url: string) => void; readonly nowMs?: number },
  ): void {
    this._summary = summary;
    this._onNavigate = opts?.onNavigate;
    this._nowMs = opts?.nowMs;
    if (this.isConnected) this._paint();
  }

  connectedCallback(): void {
    this._paint();
  }

  connectedMoveCallback(): void {
    /* moveBefore() safe */
  }

  private _paint(): void {
    if (!this._summary) return;
    renderFlywheelGlance(this, this._summary, {
      ...(this._onNavigate ? { onNavigate: this._onNavigate } : {}),
      ...(this._nowMs !== undefined ? { nowMs: this._nowMs } : {}),
    });
  }
}

export function defineFlywheelGlance(): void {
  if (typeof customElements !== 'undefined' && !customElements.get(IMP_FLYWHEEL_GLANCE_TAG)) {
    customElements.define(IMP_FLYWHEEL_GLANCE_TAG, ImpFlywheelGlance);
  }
}
