/**
 * Domain-free Omnibox query routing, multi-token fuzzy/prefix/acronym scoring,
 * match-span extraction, category grouping, and version-memoized source caching.
 */
import type { JsonValue, UiState } from '../core/state';

export type OmniboxTrigger = '/' | '>' | '@' | '#' | ':' | '';

export interface OmniboxMatchSpan {
  readonly start: number;
  readonly end: number;
}

export interface OmniboxCandidate {
  readonly id: string;
  readonly label: string;
  readonly description?: string;
  readonly category?: string;
  readonly badge?: string;
  readonly keywords?: readonly string[];
  readonly scoreBoost?: number;
  readonly updatedMs?: number;
}

export interface OmniboxScoreResult {
  readonly score: number;
  readonly spans: readonly OmniboxMatchSpan[];
}

export interface OmniboxTriggerMatch {
  readonly trigger: OmniboxTrigger;
  readonly query: string;
  readonly start: number;
  readonly end: number;
}

export interface OmniboxRankedRow<T extends OmniboxCandidate = OmniboxCandidate> {
  readonly item: T;
  readonly score: number;
  readonly spans: readonly OmniboxMatchSpan[];
  readonly groupStart?: boolean;
  readonly groupLabel?: string;
}

export interface OmniboxGroupOptions {
  readonly maxPerCategory?: number;
  readonly maxTotal?: number;
}

const WORD_SEP = /[\s._:/\\-]/;

function isWordBoundary(s: string, i: number): boolean {
  if (i <= 0) return true;
  const prev = s[i - 1]!;
  const cur = s[i]!;
  return WORD_SEP.test(prev) || (prev >= 'a' && prev <= 'z' && cur >= 'A' && cur <= 'Z');
}

function mergeSpans(spans: OmniboxMatchSpan[]): readonly OmniboxMatchSpan[] {
  if (spans.length <= 1) return spans;
  const sorted = [...spans].sort((a, b) => a.start - b.start || a.end - b.end);
  const out: OmniboxMatchSpan[] = [sorted[0]!];
  for (let i = 1; i < sorted.length; i++) {
    const cur = sorted[i]!;
    const last = out[out.length - 1]!;
    if (cur.start <= last.end) {
      out[out.length - 1] = { start: last.start, end: Math.max(last.end, cur.end) };
    } else {
      out.push(cur);
    }
  }
  return out;
}

function scoreFieldWithSpans(q: string, raw: string, collectSpans: boolean): OmniboxScoreResult | null {
  if (!raw) return null;
  const low = raw.toLowerCase();
  if (low === q) {
    return { score: 1000, spans: collectSpans ? [{ start: 0, end: raw.length }] : [] };
  }
  if (low.startsWith(q)) {
    return {
      score: 820 - Math.min(40, raw.length - q.length),
      spans: collectSpans ? [{ start: 0, end: q.length }] : [],
    };
  }
  for (let i = 1; i <= low.length - q.length; i++) {
    if (isWordBoundary(raw, i) && low.startsWith(q, i)) {
      return {
        score: 680 - Math.min(50, i),
        spans: collectSpans ? [{ start: i, end: i + q.length }] : [],
      };
    }
  }
  let qi = 0;
  let bh = 0;
  let first = -1;
  let last = -1;
  const acroSpans: OmniboxMatchSpan[] = [];
  for (let i = 0; i < low.length && qi < q.length; i++) {
    if (low[i] === q[qi] && isWordBoundary(raw, i)) {
      if (first < 0) first = i;
      last = i;
      bh++;
      qi++;
      if (collectSpans) acroSpans.push({ start: i, end: i + 1 });
    }
  }
  if (qi === q.length) {
    return {
      score: 540 + bh * 18 - Math.min(40, last - first),
      spans: collectSpans ? mergeSpans(acroSpans) : [],
    };
  }
  const sub = low.indexOf(q);
  if (sub >= 0) {
    return {
      score: 260 - Math.min(60, sub * 2),
      spans: collectSpans ? [{ start: sub, end: sub + q.length }] : [],
    };
  }
  qi = 0;
  bh = 0;
  first = -1;
  last = -1;
  let run = 0;
  const subseqSpans: OmniboxMatchSpan[] = [];
  for (let i = 0; i < low.length && qi < q.length; i++) {
    if (low[i] === q[qi]) {
      if (isWordBoundary(raw, i)) bh++;
      if (last === i - 1) run++;
      if (first < 0) first = i;
      last = i;
      qi++;
      if (collectSpans) subseqSpans.push({ start: i, end: i + 1 });
    }
  }
  if (qi < q.length) return null;
  return {
    score: Math.max(20, 130 + bh * 28 + run * 16 - Math.min(80, Math.max(0, last - first + 1 - q.length) * 3)),
    spans: collectSpans ? mergeSpans(subseqSpans) : [],
  };
}

function scoreSingleToken(token: string, cand: OmniboxCandidate): OmniboxScoreResult | null {
  let bestScore: number | null = null;
  let bestSpans: readonly OmniboxMatchSpan[] = [];
  const labelHit = scoreFieldWithSpans(token, cand.label, true);
  if (labelHit) {
    bestScore = labelHit.score;
    bestSpans = labelHit.spans;
  }
  const alt = (raw: string | undefined, weight: number): void => {
    if (!raw) return;
    const hit = scoreFieldWithSpans(token, raw, false);
    if (!hit) return;
    const weighted = hit.score * weight;
    if (bestScore === null || weighted > bestScore) {
      bestScore = weighted;
    }
  };
  alt(cand.id, 0.92);
  alt(cand.badge, 0.86);
  alt(cand.category, 0.8);
  for (const kw of cand.keywords ?? []) alt(kw, 0.88);
  alt(cand.description, 0.65);
  return bestScore === null ? null : { score: bestScore, spans: bestSpans };
}

/** Scores a candidate against a single- or multi-token query and extracts label highlight spans. */
export function scoreOmniboxCandidate(
  query: string,
  cand: OmniboxCandidate,
  frecency = 0,
  nowMs = 0,
): OmniboxScoreResult | null {
  const q = query.trim().toLowerCase();
  const recencyBoost =
    cand.updatedMs && nowMs > cand.updatedMs
      ? Math.max(0, 36 - Math.min(36, Math.floor((nowMs - cand.updatedMs) / 3_600_000)))
      : 0;
  const boost = (cand.scoreBoost ?? 0) + frecency + recencyBoost;
  if (!q) return { score: 100 + boost, spans: [] };

  const tokens = q.split(/\s+/).filter(Boolean);
  if (tokens.length <= 1) {
    const single = scoreSingleToken(tokens[0] ?? q, cand);
    return single ? { score: single.score + boost, spans: single.spans } : null;
  }

  let total = 0;
  const allSpans: OmniboxMatchSpan[] = [];
  for (const tok of tokens) {
    const hit = scoreSingleToken(tok, cand);
    if (!hit) return null;
    total += hit.score;
    for (const sp of hit.spans) allSpans.push(sp);
  }
  return {
    score: total / tokens.length + boost + 40,
    spans: mergeSpans(allSpans),
  };
}

/** Backward-compatible numeric fuzzy score wrapper used by `<imp-omnibox>` and tests. */
export function scoreFuzzyQuery(query: string, cand: OmniboxCandidate, frecency = 0): number | null {
  return scoreOmniboxCandidate(query, cand, frecency)?.score ?? null;
}

/** Detects `/`, `>`, `:`, inline `@`/`#` (or `/`), browse-all, or passive live (`''`) triggers at the active caret. */
export function matchOmniboxTrigger(
  text: string,
  caret: number,
  allowed: ReadonlySet<OmniboxTrigger>,
  inlineSlash = false,
  browseAll = false,
  liveSearch = false,
): OmniboxTriggerMatch | null {
  if (!text) {
    return browseAll && allowed.has('') ? { trigger: '', query: '', start: 0, end: 0 } : null;
  }
  const c0 = text[0] as OmniboxTrigger;
  if (!inlineSlash && (c0 === '/' || c0 === '>' || c0 === ':') && allowed.has(c0) && !text.includes('\n')) {
    return {
      trigger: c0,
      query: c0 === '>' || c0 === ':' ? text.slice(1).trimStart() : text.slice(1),
      start: 0,
      end: text.length,
    };
  }
  const end = Math.max(0, Math.min(caret, text.length));
  let i = end - 1;
  while (i >= 0 && !/\s/.test(text[i]!)) i--;
  const start = i + 1;
  const trig = text[start] as OmniboxTrigger | undefined;
  if (start < end && trig && (trig === '@' || trig === '#' || (inlineSlash && trig === '/')) && allowed.has(trig)) {
    return { trigger: trig, query: text.slice(start + 1, end), start, end };
  }
  if (browseAll && allowed.has('') && !text.includes('\n')) {
    return { trigger: '', query: text, start: 0, end: text.length };
  }
  if (liveSearch && allowed.has('') && !text.includes('\n') && text.trim().length >= 2) {
    return { trigger: '', query: text.trim(), start: 0, end: text.length };
  }
  return null;
}

/**
 * Orders ranked omnibox items by category group (highest-scoring group first), caps per-category
 * noise when multiple categories are present, and annotates `groupStart` boundaries.
 */
export function groupAndCapOmniboxResults<T extends OmniboxCandidate>(
  ranked: readonly OmniboxRankedRow<T>[],
  opts?: OmniboxGroupOptions,
): readonly OmniboxRankedRow<T>[] {
  if (ranked.length === 0) return [];
  const maxTotal = opts?.maxTotal ?? 48;
  const maxPerCat = opts?.maxPerCategory ?? 8;

  const groups = new Map<string, OmniboxRankedRow<T>[]>();
  const groupTop = new Map<string, number>();
  for (const row of ranked) {
    const cat = row.item.category?.trim() || 'Other';
    let list = groups.get(cat);
    if (!list) {
      list = [];
      groups.set(cat, list);
      groupTop.set(cat, row.score);
    } else if (row.score > (groupTop.get(cat) ?? -1e9)) {
      groupTop.set(cat, row.score);
    }
    list.push(row);
  }

  const orderedCats = [...groups.keys()].sort(
    (a, b) => (groupTop.get(b) ?? 0) - (groupTop.get(a) ?? 0) || a.localeCompare(b),
  );
  const multi = orderedCats.length > 1;
  const out: OmniboxRankedRow<T>[] = [];
  for (const cat of orderedCats) {
    const rows = [...groups.get(cat)!].sort((a, b) => b.score - a.score);
    const limit = multi ? Math.min(rows.length, maxPerCat) : rows.length;
    for (let i = 0; i < limit && out.length < maxTotal; i++) {
      const r = rows[i]!;
      out.push(
        multi
          ? { item: r.item, score: r.score, spans: r.spans, groupLabel: cat, ...(i === 0 ? { groupStart: true } : {}) }
          : { item: r.item, score: r.score, spans: r.spans },
      );
    }
  }
  return out;
}

/** Splits `label` into plain vs matched segments for safe DOM `<mark>` rendering. */
export function splitOmniboxLabelSpans(
  label: string,
  spans: readonly OmniboxMatchSpan[],
): readonly { readonly text: string; readonly hit: boolean }[] {
  if (!spans.length) return [{ text: label, hit: false }];
  const out: { readonly text: string; readonly hit: boolean }[] = [];
  let cur = 0;
  for (const sp of spans) {
    if (sp.start > cur) out.push({ text: label.slice(cur, sp.start), hit: false });
    out.push({ text: label.slice(sp.start, sp.end), hit: true });
    cur = sp.end;
  }
  if (cur < label.length) out.push({ text: label.slice(cur), hit: false });
  return out;
}

export const OMNIBOX_FILTER_PILLS: readonly { readonly trig: OmniboxTrigger; readonly label: string }[] = [
  { trig: '', label: 'All' },
  { trig: '/', label: '/ Commands' },
  { trig: '@', label: '@ Mentions' },
  { trig: '#', label: '# Items' },
  { trig: ':', label: ': Jump' },
];

const DRAFTS_KEY = 'imp.omnibox.drafts.v2', FRECENCY_KEY = 'imp.omnibox.frecency.v2';
const MAX_STORED = 64, BAD_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const memStore = new Map<string, Record<string, JsonValue>>();
let persistHost = { state: null as Pick<UiState, 'local'> | null, now: Date.now as () => number };

export function setOmniboxPersistenceHost(next: { readonly state?: Pick<UiState, 'local'> | null; readonly now?: () => number }): void {
  if ('state' in next) persistHost.state = next.state ?? null;
  if (next.now) persistHost.now = next.now;
}
function readPersistedMap(key: string): Record<string, JsonValue> {
  const sv = persistHost.state?.local<Record<string, JsonValue>>('persisted', key, {}).peek();
  if (sv && typeof sv === 'object' && !Array.isArray(sv)) return { ...sv };
  try {
    const p: unknown = JSON.parse(globalThis.localStorage?.getItem(key) ?? 'null');
    if (p && typeof p === 'object' && !Array.isArray(p)) return { ...(p as Record<string, JsonValue>) };
  } catch { /* storage unavailable */ }
  return { ...(memStore.get(key) ?? {}) };
}
function writePersistedMap(key: string, next: Record<string, JsonValue>): void {
  const ks = Object.keys(next).filter((k) => !BAD_KEYS.has(k)), out: Record<string, JsonValue> = {};
  for (const k of ks.slice(Math.max(0, ks.length - MAX_STORED))) out[k] = next[k]!;
  memStore.set(key, out);
  if (persistHost.state) persistHost.state.local<Record<string, JsonValue>>('persisted', key, {}).value = out;
  try {
    if (!Object.keys(out).length) globalThis.localStorage?.removeItem(key);
    else globalThis.localStorage?.setItem(key, JSON.stringify(out));
  } catch { /* noop */ }
}
export const loadTargetDraft = (bucket: string, scopeId: string): string => {
  const v = readPersistedMap(bucket)[scopeId];
  return typeof v === 'string' ? v : '';
};
export function saveTargetDraft(bucket: string, scopeId: string, text: string): void {
  if (BAD_KEYS.has(scopeId)) return;
  const map = readPersistedMap(bucket);
  delete map[scopeId];
  if (text) map[scopeId] = text;
  writePersistedMap(bucket, map);
}
export function recordOmniboxFrecency(itemId: string, atMs = persistHost.now()): void {
  if (!itemId || BAD_KEYS.has(itemId)) return;
  const map = readPersistedMap(FRECENCY_KEY), cur = map[itemId] as { readonly c?: number } | undefined;
  delete map[itemId];
  map[itemId] = { c: typeof cur?.c === 'number' && Number.isFinite(cur.c) ? Math.min(32, cur.c + 1) : 1, t: atMs };
  writePersistedMap(FRECENCY_KEY, map);
}
function scoreFrecencyEntry(
  cur: unknown,
  nowMs: number,
): number {
  const rec = cur as { readonly c?: number; readonly t?: number } | undefined;
  return rec && typeof rec.c === 'number' && typeof rec.t === 'number'
    ? Math.min(320, (rec.c * 45) / (1 + Math.max(0, (nowMs - rec.t) / 3_600_000) / 24))
    : 0;
}
export function snapshotOmniboxFrecency(nowMs = persistHost.now()): (itemId: string) => number {
  const map = readPersistedMap(FRECENCY_KEY);
  return (itemId: string): number => scoreFrecencyEntry(map[itemId], nowMs);
}
export function getOmniboxFrecency(itemId: string, nowMs = persistHost.now()): number {
  return scoreFrecencyEntry(readPersistedMap(FRECENCY_KEY)[itemId], nowMs);
}
export const clearOmniboxPersistence = (): void => {
  for (const k of [DRAFTS_KEY, FRECENCY_KEY, 'imp.composer.drafts.v2']) writePersistedMap(k, {});
};

/** Simple version-memoized cache so Store indexing never recomputes on omnibox keystrokes. */
export function createOmniboxVersionedCache<T>(
  build: () => readonly T[],
  getVersion: () => number | string,
): () => readonly T[] {
  let lastVersion: number | string | null = null;
  let cached: readonly T[] = [];
  return () => {
    const cur = getVersion();
    if (lastVersion === cur) return cached;
    lastVersion = cur;
    cached = build();
    return cached;
  };
}

export function makeEl<K extends keyof HTMLElementTagNameMap>(
  doc: Document,
  tag: K,
  cls: string,
  part?: string,
  text?: string,
): HTMLElementTagNameMap[K] {
  const n = doc.createElement(tag);
  if (cls) n.className = cls;
  if (part) n.dataset['part'] = part;
  if (text !== undefined) n.textContent = text;
  return n;
}

export const makeIcon = (doc: Document, name: string, size: 'sm' | 'md' = 'sm'): HTMLElement =>
  Object.assign(doc.createElement('imp-icon'), { name, size });

export const emitImp = (t: EventTarget, type: string, detail?: unknown, cancelable = false): boolean =>
  t.dispatchEvent(new CustomEvent(type, { bubbles: true, composed: true, cancelable, detail }));

export const showPopoverSafe = (el: HTMLElement | null): void => {
  try {
    if (el && !el.matches(':popover-open')) el.showPopover();
  } catch { /* noop */ }
};

export const hidePopoverSafe = (el: HTMLElement | null): void => {
  try {
    if (el?.matches(':popover-open')) el.hidePopover();
  } catch { /* noop */ }
};

export function upgradeProps(el: object, names: readonly string[]): void {
  const r = el as Record<string, unknown>;
  for (const k of names) {
    if (Object.hasOwn(r, k)) {
      const v = r[k];
      delete r[k];
      r[k] = v;
    }
  }
}

export function setComboboxAria(ta: HTMLElement, listId: string): void {
  for (const [k, v] of [
    ['role', 'combobox'],
    ['aria-autocomplete', 'list'],
    ['aria-haspopup', 'listbox'],
    ['aria-expanded', 'false'],
    ['aria-controls', listId],
    ['aria-multiline', 'true'],
  ] as const) {
    ta.setAttribute(k, v);
  }
}

export function syncAutoGrow(ta: HTMLTextAreaElement, maxPx: number): void {
  ta.style.blockSize = '0px';
  const sc = ta.scrollHeight;
  const cap = maxPx > 0 ? maxPx : 168;
  if (sc > 0) ta.style.blockSize = `${Math.min(sc, cap)}px`;
  else ta.style.removeProperty('block-size');
  ta.style.overflowY = sc > cap ? 'auto' : 'hidden';
}

/** Media query matching coarse-pointer and mobile/compact touch keyboards where bare Enter inserts a newline. */
export const ENTER_NEWLINE_MEDIA =
  '(pointer: coarse), (hover: none) and (any-pointer: coarse), (max-width: 767.98px) and (any-pointer: coarse)';

export type EnterKeyAction = 'none' | 'newline' | 'submit';
export type ImeKeyEventLike = Pick<KeyboardEvent, 'key' | 'isComposing' | 'keyCode'>;
export type EnterKeyEventLike = Pick<
  KeyboardEvent,
  'key' | 'shiftKey' | 'metaKey' | 'ctrlKey' | 'altKey' | 'isComposing' | 'keyCode'
>;
export interface MediaQueryViewLike {
  readonly matchMedia?: (query: string) => {
    readonly matches: boolean;
    readonly addEventListener?: (type: 'change', listener: () => void, options?: AddEventListenerOptions) => void;
  };
}

export const isImeComposing = (ev: ImeKeyEventLike, active = false): boolean =>
  active || ev.isComposing || ev.keyCode === 229 || ev.key === 'Process';

/** Returns true when bare Enter should insert a newline instead of submitting (mobile / coarse-pointer keyboards). */
export function prefersEnterNewline(view?: MediaQueryViewLike | null): boolean {
  return typeof view?.matchMedia === 'function' ? Boolean(view.matchMedia(ENTER_NEWLINE_MEDIA).matches) : false;
}

/** Subscribes to dynamic pointer/hover/viewport changes affecting {@link prefersEnterNewline}. */
export function watchEnterNewline(
  view: MediaQueryViewLike | null | undefined,
  onChange: () => void,
  signal: AbortSignal,
): void {
  if (typeof view?.matchMedia !== 'function') return;
  view.matchMedia(ENTER_NEWLINE_MEDIA).addEventListener?.('change', onChange, { signal });
}

/** Resolves an Enter keydown after any active completion-popup selection check. */
export function resolveEnterKeyAction(
  ev: EnterKeyEventLike,
  opts: { readonly enterNewline: boolean; readonly composing?: boolean },
): EnterKeyAction {
  if (isImeComposing(ev, opts.composing) || ev.key !== 'Enter' || ev.altKey) return 'none';
  const hasMeta = Boolean(ev.metaKey), hasCtrl = Boolean(ev.ctrlKey);
  if (hasMeta || hasCtrl) return hasMeta !== hasCtrl && !ev.shiftKey ? 'submit' : 'none';
  return ev.shiftKey || opts.enterNewline ? 'newline' : 'submit';
}

/** Resolves `enterkeyhint` so soft keyboards show a return key whenever bare Enter inserts a newline. */
export function resolveEnterKeyHint(opts: {
  readonly enterNewline: boolean;
  readonly popupAction?: boolean;
}): 'enter' | 'send' | 'go' {
  return opts.popupAction ? 'go' : opts.enterNewline ? 'enter' : 'send';
}

/** Keeps the active caret visible inside an overflowing contenteditable input without scrolling ancestors. */
export function scrollSelectionIntoView(inp: HTMLElement | null): void {
  if (!inp || inp.scrollHeight <= inp.clientHeight) return;
  const sel = inp.ownerDocument?.defaultView?.getSelection?.();
  if (!sel || !sel.rangeCount || !sel.anchorNode || !inp.contains(sel.anchorNode)) return;
  const rect = sel.getRangeAt(0).getClientRects?.()[0];
  const el = sel.anchorNode.nodeType === 1 ? (sel.anchorNode as HTMLElement) : sel.anchorNode.parentElement;
  const cr = rect && rect.height > 0 ? rect : el?.getBoundingClientRect?.();
  const ir = inp.getBoundingClientRect?.();
  if (!cr || !ir) return;
  if (cr.bottom > ir.bottom) inp.scrollTop += cr.bottom - ir.bottom;
  else if (cr.top < ir.top) inp.scrollTop -= ir.top - cr.top;
}

export function syncTargetPill(
  pill: HTMLElement | null,
  txt: HTMLElement | null,
  clr: HTMLButtonElement | null,
  t: { readonly label: string; readonly clearable?: boolean } | null,
): void {
  if (!pill || !txt || !clr) return;
  pill.hidden = !t;
  if (t) {
    txt.textContent = t.label;
    clr.hidden = t.clearable === false;
    clr.setAttribute('aria-label', `Clear ${t.label}`);
  }
}

export function renderOmniboxLabelSpans(doc: Document, label: string, spans: readonly OmniboxMatchSpan[]): HTMLElement {
  const el = makeEl(doc, 'span', 'imp-omnibox-option-label');
  for (const seg of splitOmniboxLabelSpans(label, spans)) {
    el.appendChild(seg.hit ? makeEl(doc, 'mark', 'imp-omnibox-mark', undefined, seg.text) : doc.createTextNode(seg.text));
  }
  return el;
}

export function syncOmniboxFilterChips(
  flt: HTMLElement | null,
  providers: readonly { readonly triggers?: readonly OmniboxTrigger[]; readonly triggerLabels?: Partial<Readonly<Record<OmniboxTrigger, string>>> }[],
): void {
  if (!flt) return;
  const activeTrigs = new Set<OmniboxTrigger>(['', '/']);
  const labels = new Map<OmniboxTrigger, string>();
  for (const p of providers) {
    for (const t of p.triggers ?? ['/', '>']) activeTrigs.add(t);
    if (p.triggerLabels) {
      for (const [k, v] of Object.entries(p.triggerLabels)) {
        if (v) labels.set(k as OmniboxTrigger, v);
      }
    }
  }
  for (const fp of OMNIBOX_FILTER_PILLS) {
    const btn = flt.querySelector<HTMLButtonElement>(`[data-trig="${CSS.escape(fp.trig)}"]`);
    if (!btn) continue;
    btn.hidden = !activeTrigs.has(fp.trig);
    btn.textContent = labels.get(fp.trig) ?? fp.label;
  }
}

export function buildOmniboxFilterBar(doc: Document): HTMLDivElement {
  const flt = makeEl(doc, 'div', 'imp-omnibox-filters', 'filters');
  flt.hidden = true;
  for (const fp of OMNIBOX_FILTER_PILLS) {
    const b = Object.assign(makeEl(doc, 'button', 'imp-omnibox-filter-chip', undefined, fp.label), { type: 'button' as const });
    b.dataset['trig'] = fp.trig;
    flt.appendChild(b);
  }
  return flt;
}

export function renderOmniboxOptionRow(
  doc: Document,
  row: HTMLDivElement,
  opt: {
    readonly uid: number;
    readonly index: number;
    readonly active: boolean;
    readonly item: { readonly id: string; readonly label: string; readonly description?: string; readonly category?: string; readonly icon?: string; readonly badge?: string; readonly disabled?: boolean };
    readonly spans: readonly OmniboxMatchSpan[];
    readonly groupStart?: boolean;
    readonly groupLabel?: string;
    readonly chord?: string;
    readonly isOneWay: boolean;
  },
): void {
  const { item: it, index, active, groupLabel } = opt;
  const desc = it.description ?? it.category;
  const badgeTxt = it.badge ?? (groupLabel ? '' : it.category);
  Object.assign(row, { id: `imp-omnibox-opt-${opt.uid}-${index}` });
  row.dataset['index'] = String(index);
  row.dataset['itemId'] = it.id;
  row.toggleAttribute('data-group-start', Boolean(opt.groupStart));
  if (groupLabel) row.dataset['group'] = groupLabel;
  else delete row.dataset['group'];
  row.setAttribute('aria-selected', String(active));
  row.toggleAttribute('data-active', active);
  if (it.disabled) row.setAttribute('aria-disabled', 'true');
  else row.removeAttribute('aria-disabled');
  const kids: Node[] = [];
  const main = makeEl(doc, 'span', 'imp-omnibox-option-main');
  const trail = makeEl(doc, 'span', 'imp-omnibox-option-trail');
  if (it.icon) {
    const ic = makeIcon(doc, it.icon);
    ic.classList.add('imp-omnibox-option-icon');
    kids.push(ic);
  } else {
    kids.push(makeEl(doc, 'span', 'imp-omnibox-option-icon-spacer'));
  }
  main.appendChild(renderOmniboxLabelSpans(doc, it.label, opt.spans));
  if (desc) main.appendChild(makeEl(doc, 'span', 'imp-omnibox-option-desc', undefined, desc));
  kids.push(main);
  if (badgeTxt) trail.appendChild(makeEl(doc, 'span', 'imp-omnibox-cat', undefined, badgeTxt));
  if (opt.isOneWay) {
    const b = Object.assign(doc.createElement('imp-badge'), { tone: 'warn', variant: 'soft', size: 'sm' });
    b.dataset['part'] = 'one-way';
    b.append(makeIcon(doc, 'alert-triangle'), doc.createTextNode('Confirm'));
    trail.appendChild(b);
  }
  if (opt.chord) {
    const k = Object.assign(doc.createElement('imp-kbd'), { chord: opt.chord });
    k.dataset['part'] = 'chord';
    trail.appendChild(k);
  }
  if (trail.childNodes.length) kids.push(trail);
  row.replaceChildren(...kids);
}

export function syncOmniboxActiveFilterBar(
  flt: HTMLElement | null,
  start: number,
  browseAll: boolean,
  curTrig: string,
  hasSpace: boolean,
): void {
  if (!flt) return;
  const show = start === 0 && (browseAll || curTrig === '>' || curTrig === ':' || curTrig === '/' || curTrig === '#' || (curTrig === '@' && !hasSpace));
  flt.hidden = !show;
  const activeTrig = curTrig === '>' ? '' : curTrig;
  if (show) {
    for (const b of flt.querySelectorAll<HTMLButtonElement>('[data-trig]')) {
      b.toggleAttribute('data-active', (b.dataset['trig'] ?? '') === activeTrig);
    }
  }
}

export function syncOmniboxGroupHeader(
  doc: Document,
  list: HTMLElement,
  hdrs: Map<string, HTMLDivElement>,
  keepHdrs: Set<string>,
  cur: ChildNode,
  index: number,
  label: string,
): ChildNode {
  const hk = `hdr:${index}:${label}`;
  keepHdrs.add(hk);
  let hdr = hdrs.get(hk);
  if (!hdr) {
    hdr = makeEl(doc, 'div', 'imp-omnibox-group-hdr', 'group-header', label);
    hdr.setAttribute('role', 'presentation');
    hdrs.set(hk, hdr);
  } else if (hdr.textContent !== label) {
    hdr.textContent = label;
  }
  hdr.toggleAttribute('data-first', index === 0);
  if (cur.nextSibling !== hdr) list.insertBefore(hdr, cur.nextSibling);
  return hdr;
}
