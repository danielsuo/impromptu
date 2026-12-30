// Shared compact, non-interactive `Listening · N` status pill composing `<imp-badge>`
// (styled via `./badge.css` with zero paired CSS, tabular-nums, and non-color shape dots).

import { MISSING_VALUE, formatCount } from '../core/format';
import { type BadgeSize, type BadgeTone, type ImpBadge, defineBadge } from './badge';

/** Resolved display state for a shared listener/trigger status pill. */
export type ListeningPillState = 'listening' | 'paused' | 'idle' | 'offline' | 'error';

/** Input describing active and paused background listeners (domain-free). */
export interface ListeningPillInput {
  /** Verified count of active listeners, or `null` when unknown/unloaded. */
  readonly count: number | null;
  /** Optional count of listeners currently paused by policy. */
  readonly pausedCount?: number;
  /** True when the active scope (or all scopes) is paused. */
  readonly paused?: boolean;
  /** True when viewing a cached/disconnected snapshot. */
  readonly offline?: boolean;
  /** True when the latest listener read or policy check failed. */
  readonly error?: boolean;
  /** Optional badge size (`sm` default keeps chrome pills <= 24px). */
  readonly size?: BadgeSize;
  /** Optional noun (singular/plural) for the accessible label. */
  readonly noun?: string;
}

/** Pure, deterministic presentation model returned by `resolveListeningPill`. */
export interface ListeningPillModel {
  readonly state: ListeningPillState;
  readonly tone: BadgeTone;
  readonly size: BadgeSize;
  readonly count: number | null;
  readonly pausedCount: number;
  readonly countText: string;
  readonly text: string;
  readonly ariaLabel: string;
}

const normCount = (v: number | null | undefined): number | null =>
  typeof v === 'number' && Number.isFinite(v) ? Math.max(0, Math.trunc(v)) : null;

const pluralize = (n: number, noun: string): string => (n === 1 ? noun : `${noun}s`);

/** Resolves a `ListeningPillInput` into its state, CVD-safe `<imp-badge>` tone, and text. */
export function resolveListeningPill(input: ListeningPillInput): ListeningPillModel {
  const count = normCount(input.count);
  const pausedCount = normCount(input.pausedCount) ?? 0;
  const size: BadgeSize = input.size === 'md' || input.size === 'lg' ? input.size : 'sm';
  const noun = (input.noun ?? 'trigger').trim() || 'trigger';
  const countText = count === null ? MISSING_VALUE : formatCount(count);

  if (input.error) {
    return {
      state: 'error',
      tone: 'danger',
      size,
      count,
      pausedCount,
      countText,
      text: `Degraded · ${countText}`,
      ariaLabel:
        count === null
          ? `Listener status degraded, ${noun} count unavailable`
          : `Listener status degraded, ${countText} active ${pluralize(count, noun)}`,
    };
  }
  if (input.offline) {
    return {
      state: 'offline',
      tone: 'neutral',
      size,
      count,
      pausedCount,
      countText,
      text: `Offline · ${countText}`,
      ariaLabel:
        count === null
          ? `Offline, ${noun} count unavailable`
          : `Offline snapshot, ${countText} ${pluralize(count, noun)}`,
    };
  }
  const allPaused = Boolean(input.paused) || (count === 0 && pausedCount > 0);
  if (allPaused) {
    const shown = pausedCount > 0 ? formatCount(pausedCount) : countText;
    const shownNum = pausedCount > 0 ? pausedCount : count;
    return {
      state: 'paused',
      tone: 'warn',
      size,
      count,
      pausedCount,
      countText: shown,
      text: `Paused · ${shown}`,
      ariaLabel:
        shownNum === null
          ? `Listening paused, ${noun} count unavailable`
          : `Listening paused, ${shown} ${pluralize(shownNum, noun)} paused`,
    };
  }
  if (count !== null && count > 0) {
    const partial = pausedCount > 0;
    const totalText = partial ? `${countText}/${formatCount(count + pausedCount)}` : countText;
    return {
      state: 'listening',
      tone: 'ok',
      size,
      count,
      pausedCount,
      countText: totalText,
      text: `Listening · ${totalText}`,
      ariaLabel: partial
        ? `Listening to ${countText} active ${pluralize(count, noun)}, ${formatCount(pausedCount)} paused`
        : `Listening to ${countText} active ${pluralize(count, noun)}`,
    };
  }
  return {
    state: 'idle',
    tone: 'neutral',
    size,
    count,
    pausedCount,
    countText,
    text: `Listening · ${countText}`,
    ariaLabel:
      count === null
        ? `Listening status loading, ${noun} count unavailable`
        : `Idle, 0 active ${pluralize(0, noun)}`,
  };
}

/** Updates an existing `<imp-badge data-imp-listening-pill>` element in place. */
export function syncListeningPill(el: ImpBadge, input: ListeningPillInput): ListeningPillModel {
  const model = resolveListeningPill(input);
  el.setAttribute('data-imp-listening-pill', '');
  el.setAttribute('data-listening-state', model.state);
  if (model.count === null) el.removeAttribute('data-listening-count');
  else el.setAttribute('data-listening-count', String(model.count));
  if (model.pausedCount > 0) el.setAttribute('data-paused-count', String(model.pausedCount));
  else el.removeAttribute('data-paused-count');
  el.setAttribute('variant', 'soft');
  el.setAttribute('size', model.size);
  el.setAttribute('tone', model.tone);
  el.setAttribute('dot', '');
  el.setAttribute('role', 'status');
  el.setAttribute('aria-label', model.ariaLabel);
  el.setAttribute('title', model.ariaLabel);
  if (el.textContent !== model.text) el.textContent = model.text;
  return model;
}

/** Creates a shared `<imp-badge data-imp-listening-pill>` element for chrome or cockpit headers. */
export function createListeningPill(
  doc: Document,
  input: ListeningPillInput = { count: null },
): ImpBadge {
  defineBadge();
  const el = doc.createElement('imp-badge') as ImpBadge;
  syncListeningPill(el, input);
  return el;
}
