// workbench.drafts — Lazy local-first Omnibox Drafts view (/?view=drafts).
import { formatDate, formatRelativeTime } from '@imp/core/format';
import { type ReadonlySignal, computed, effect, signal, untrack } from '@imp/core/reactive';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpIcon, defineIcon } from '@imp/components/icon';
import { isPlainEscape, registerPageSearch } from '@imp/components/omnibox_search';
import { type ImpStateCard, defineStateCard } from '@imp/components/state_card';
import { type ImpToast, createWorkingToasts } from '@imp/components/toast';
import {
  type DraftStore,
  type OmniboxDraft,
  PRIMARY_SPACE_ID,
  formatThreadShortId,
  isVisibleOmniboxDraft,
  mergeRestoredDraft,
  normalizeDraftOrigin,
  parseSpaceDraftKey,
} from './omnibox';
import {
  DRAFTS_PAGE_ID,
  SETTINGS_PAGE_ID,
  type SpaceInfo,
  type WorkbenchPageDescriptor,
  type WorkbenchPageRegistry,
  normalizeSpaceId,
  pageParamDefault,
  resolveDefaultPage,
} from './pages';

export interface DraftNavOptions {
  readonly composerTarget?: { readonly pageId: string; readonly detailParam: string } | null;
  readonly defaultView?: string;
  readonly primaryStoreId?: string;
}

export interface DraftNavResult {
  readonly patch: Record<string, string> & { readonly view: string };
  readonly chipDismissed: boolean;
  readonly uncollapseDetail: boolean;
  readonly fallback: boolean;
  readonly missingLabel?: string;
}

export interface DraftRowView {
  readonly key: string;
  readonly draft: OmniboxDraft;
  readonly preview: string;
  readonly attachmentCount: number;
  readonly attachmentSummary: string;
  readonly targetLabel: string;
  readonly originLabel: string;
  readonly relTime: string;
  readonly absTime: string;
  readonly isoTime: string;
  readonly returnedFromTurnId?: string;
  readonly audience?: 'agent' | 'people';
  readonly storeId: string;
  readonly spaceLabel?: string;
  readonly isShared: boolean;
}

export interface WorkbenchDraftsOptions {
  readonly drafts: DraftStore;
  readonly pages: ReadonlySignal<WorkbenchPageRegistry>;
  readonly query: ReadonlySignal<string>;
  readonly setQuery: (q: string) => void;
  readonly spaces?: ReadonlySignal<readonly SpaceInfo[]>;
  readonly activeSpaceId?: ReadonlySignal<string>;
  readonly primaryStoreId?: string;
  readonly onResume: (key: string) => void;
  readonly onDraftCleared?: (key: string) => void;
  readonly onRestoreDraft?: (key: string, draft: OmniboxDraft) => void;
  readonly onFinalizeDiscard?: (key: string, draft: OmniboxDraft) => void;
  readonly isPurged?: () => boolean;
  readonly undoMs?: number;
  readonly signal: AbortSignal;
}

const CSS = `@layer widgets{
.imp-wb-dr{display:flex;flex-direction:column;block-size:100%;inline-size:100%;padding-block:var(--imp-space-3) calc(var(--imp-space-4) + var(--imp-reserve-bottom,0px));padding-inline:var(--imp-space-4);gap:var(--imp-space-2);overflow-y:auto;overflow-x:clip;overscroll-behavior-y:contain;-webkit-overflow-scrolling:touch;background:var(--imp-surface-2);box-sizing:border-box;min-inline-size:0;min-block-size:0}
.imp-wb-dr-head{display:flex;align-items:center;gap:var(--imp-space-2);flex:none;min-inline-size:0}
.imp-wb-dr-q{flex:1 1 auto;min-inline-size:0;block-size:var(--imp-control-sm);padding-inline:var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border);border-radius:var(--imp-radius-sm);background:var(--imp-surface-1);color:var(--imp-fg);font:inherit;font-size:var(--imp-fs-sm);box-sizing:border-box}
.imp-wb-dr-q:focus-visible,.imp-wb-dr-open:focus-visible,.imp-wb-dr-del:focus-visible,.imp-wb-dr-clr:focus-visible{outline:2px solid var(--imp-focus-ring);outline-offset:-2px}
.imp-wb-dr-cnt{flex:none;font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);font-variant-numeric:tabular-nums;white-space:nowrap}
.imp-wb-dr-clr{flex:none;min-block-size:var(--imp-control-sm);padding-inline:var(--imp-space-2);border:var(--imp-border-width) solid var(--imp-border);border-radius:var(--imp-radius-sm);background:transparent;color:var(--imp-fg-muted);font:inherit;font-size:var(--imp-fs-xs);cursor:pointer;touch-action:manipulation}
.imp-wb-dr-list{display:flex;flex-direction:column;margin:0;padding:0;list-style:none;border-block-start:var(--imp-border-width) solid var(--imp-border-subtle);min-inline-size:0}
.imp-wb-dr-row{display:flex;align-items:center;gap:var(--imp-space-1);block-size:2.25rem;max-block-size:2.5rem;border-block-end:var(--imp-border-width) solid var(--imp-border-subtle);box-sizing:border-box;min-inline-size:0;contain:layout style;content-visibility:auto;contain-intrinsic-block-size:2.25rem}
.imp-wb-dr-open{flex:1 1 auto;min-inline-size:0;block-size:100%;display:flex;align-items:center;gap:var(--imp-space-2);padding-block:0;padding-inline:var(--imp-space-2);border:0;border-radius:var(--imp-radius-xs);background:transparent;color:var(--imp-fg);font:inherit;text-align:start;cursor:pointer;touch-action:manipulation;overflow:hidden}
.imp-wb-dr-text{flex:1 1 auto;min-inline-size:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-size:var(--imp-fs-sm);line-height:1.25}
.imp-wb-dr-meta{display:inline-flex;align-items:center;gap:var(--imp-space-2);flex:none;max-inline-size:58%;min-inline-size:0;font-size:var(--imp-fs-xs);line-height:1.2;color:var(--imp-fg-muted);font-variant-numeric:tabular-nums;overflow:hidden}
.imp-wb-dr-att{display:inline-flex;align-items:center;gap:var(--imp-space-0h);flex:none;white-space:nowrap}
.imp-wb-dr-orig{min-inline-size:0;overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.imp-wb-dr-time{flex:none;white-space:nowrap;color:var(--imp-fg-subtle)}
.imp-wb-dr-del{flex:none;display:inline-flex;align-items:center;justify-content:center;inline-size:var(--imp-control-sm);block-size:var(--imp-control-sm);padding:0;border:0;border-radius:var(--imp-radius-xs);background:transparent;color:var(--imp-fg-muted);cursor:pointer;touch-action:manipulation}
.imp-wb-dr [hidden]{display:none}
@media (hover:hover) and (pointer:fine){.imp-wb-dr-open:hover,.imp-wb-dr-del:hover,.imp-wb-dr-clr:hover{background:var(--imp-state-hover);color:var(--imp-fg)}}
@media (any-pointer:coarse){
.imp-wb-dr-row{block-size:var(--imp-touch-min);max-block-size:3.5rem;contain-intrinsic-block-size:var(--imp-touch-min)}
.imp-wb-dr-open,.imp-wb-dr-q{min-block-size:var(--imp-touch-min)}
.imp-wb-dr-del,.imp-wb-dr-clr{min-inline-size:var(--imp-touch-min);min-block-size:var(--imp-touch-min)}
}
@media (max-width:768px){
.imp-wb-dr-row{block-size:3.25rem;max-block-size:3.5rem;contain-intrinsic-block-size:3.25rem}
.imp-wb-dr-open{flex-direction:column;align-items:stretch;justify-content:center;gap:var(--imp-space-0h);min-block-size:var(--imp-touch-min)}
.imp-wb-dr-text{flex:none}
.imp-wb-dr-meta{max-inline-size:100%;gap:var(--imp-space-1)}
.imp-wb-dr-time{margin-inline-start:auto}
.imp-wb-dr-del,.imp-wb-dr-clr{min-inline-size:var(--imp-touch-min);min-block-size:var(--imp-touch-min)}
}}`;

const styled = new WeakSet<Document>();
function ensureCss(doc: Document): void {
  if (styled.has(doc)) return;
  const C = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!C || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const s = new C();
    s.replaceSync(CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, s];
    styled.add(doc);
  } catch { /* ignore non-browser shim */ }
}

const findDetail = (reg: WorkbenchPageRegistry, dp: string): WorkbenchPageDescriptor | undefined =>
  reg.pages.find((p) => p.layout === 'split' && p.detailParam === dp);

function parseKey(key: string, primaryStoreId: string = PRIMARY_SPACE_ID) {
  const { storeId, rawKey, isScoped } = parseSpaceDraftKey(key, primaryStoreId);
  const th = rawKey.startsWith('thread:') ? rawKey.slice(7) : '';
  const tk = rawKey.startsWith('task:') ? rawKey.slice(5) : '';
  const ch = rawKey.startsWith('channel:') ? rawKey.slice(8) : '';
  const om = rawKey.startsWith('omni:') ? rawKey.slice(5) : '';
  const ci = om.indexOf(':');
  const sp: readonly [string, string] | null = ci > 0 ? [om.slice(0, ci), om.slice(ci + 1)] : null;
  return { storeId, isScoped, rawKey, th, tk, ch, om, sp };
}

function defaultNonDrafts(reg: WorkbenchPageRegistry, def?: string): WorkbenchPageDescriptor | undefined {
  let r = resolveDefaultPage(reg, def);
  if (r.pageId === DRAFTS_PAGE_ID) r = resolveDefaultPage(reg, '');
  return reg.byId.get(r.pageId) ?? reg.byId.get(SETTINGS_PAGE_ID);
}

/** Resolves a draft's exact sanitized navigation patch or default-view fallback generically from `reg`. */
export function resolveDraftNavigation(
  key: string,
  draft: OmniboxDraft,
  reg: WorkbenchPageRegistry,
  opts: DraftNavOptions = {},
): DraftNavResult {
  const primary = normalizeSpaceId(opts.primaryStoreId) || PRIMARY_SPACE_ID;
  const { storeId: keyStoreId, isScoped, th, tk, ch, om, sp } = parseKey(key, primary);
  const comp = opts.composerTarget ?? null;
  const cpg = (comp ? reg.byId.get(comp.pageId) : undefined) ?? findDetail(reg, 'thread');
  const orig = draft.origin;
  let pg: WorkbenchPageDescriptor | undefined;
  let aliasParams: Readonly<Record<string, string>> | undefined;
  let fallback = false;
  let missingLabel: string | undefined;

  if (orig) {
    const dir = reg.byId.get(orig.view);
    const al = dir ? undefined : reg.aliasById.get(orig.view);
    const hit = dir ?? al?.page;
    if (hit && hit.id !== DRAFTS_PAGE_ID) {
      pg = hit;
      aliasParams = al?.alias.params;
    } else {
      fallback = true;
      missingLabel = orig.viewLabel || orig.view;
    }
  } else if (th) {
    pg = cpg;
    if (!pg) { fallback = true; missingLabel = 'Thread'; }
  } else if (tk) {
    pg = findDetail(reg, 'task');
    if (!pg) { fallback = true; missingLabel = 'Task'; }
  } else if (ch) {
    pg = cpg?.scopeParam === 'channel' ? cpg : reg.pages.find((p) => p.scopeParam === 'channel');
    if (!pg) { fallback = true; missingLabel = ch; }
  } else if (sp) {
    pg = reg.pages.find((p) => p.scopeParam === sp[0]);
    if (!pg) { fallback = true; missingLabel = sp[1]; }
  } else if (om) {
    pg = reg.byId.get(om);
    if (!pg || pg.id === DRAFTS_PAGE_ID) { pg = undefined; fallback = true; missingLabel = om; }
  } else {
    pg = cpg ?? defaultNonDrafts(reg, opts.defaultView);
  }
  if (!pg) pg = defaultNonDrafts(reg, opts.defaultView);

  const patch: Record<string, string> & { view: string } = { view: pg?.id ?? SETTINGS_PAGE_ID };
  if (pg) {
    const allowed = new Set(pg.params);
    for (const k of pg.params) patch[k] = pageParamDefault(pg, k);
    if (aliasParams) for (const [k, v] of Object.entries(aliasParams)) if (allowed.has(k)) patch[k] = v;
    if (!fallback) {
      const merged = Object.create(null) as Record<string, string>;
      if (th && pg.detailParam === 'thread') merged['thread'] = th;
      if (tk && pg.detailParam === 'task') merged['task'] = tk;
      if (ch && pg.scopeParam === 'channel') merged['channel'] = ch;
      if (sp && pg.scopeParam === sp[0]) merged[sp[0]] = sp[1];
      if (orig) Object.assign(merged, orig.params);
      const clean = normalizeDraftOrigin({ view: pg.id, params: merged }, allowed);
      if (clean) for (const [k, v] of Object.entries(clean.params)) patch[k] = v;
    }
    if (cpg && cpg.id !== pg.id) {
      const dk = comp?.detailParam ?? cpg.detailParam;
      const sk = cpg.scopeParam;
      const cross = Object.create(null) as Record<string, string>;
      if (dk && !fallback && th) cross[dk] = th;
      if (sk && !th && !tk) {
        const sv = ch && sk === 'channel' ? ch : (sp && sp[0] === sk ? sp[1] : '');
        if (sv) cross[sk] = sv;
      }
      const cc = normalizeDraftOrigin({ view: cpg.id, params: cross }, new Set(cpg.params))?.params;
      if (dk && !allowed.has(dk)) patch[dk] = cc?.[dk] ?? pageParamDefault(cpg, dk);
      if (sk && !allowed.has(sk) && !th && !tk) patch[sk] = cc?.[sk] ?? pageParamDefault(cpg, sk);
    }
  }
  const draftStore = normalizeSpaceId(draft.storeId ?? '') || keyStoreId;
  if ((isScoped || (draftStore && draftStore !== primary)) && draftStore !== primary) {
    patch['store'] = draftStore;
  }
  const dp = pg?.layout === 'split' ? pg.detailParam : undefined;
  return {
    patch,
    chipDismissed: !fallback && !th && !tk && orig?.chipDismissedToOmni === true,
    uncollapseDetail: Boolean(dp && patch[dp] && patch[dp] !== pageParamDefault(pg, dp)),
    fallback,
    ...(missingLabel ? { missingLabel } : {}),
  };
}

/** Projects visible Omnibox drafts sorted most-recent-first and filtered by `query` and optional `spaceFilter`. */
export function buildDraftRows(
  snap: Readonly<Record<string, OmniboxDraft>>,
  reg: WorkbenchPageRegistry,
  opts: {
    readonly query?: string;
    readonly now?: number;
    readonly spaceFilter?: string;
    readonly spacesById?: ReadonlyMap<string, SpaceInfo>;
    readonly primaryStoreId?: string;
  } = {},
): DraftRowView[] {
  const q = (opts.query ?? '').trim().toLowerCase();
  const now = opts.now ?? Date.now();
  const primary = normalizeSpaceId(opts.primaryStoreId) || PRIMARY_SPACE_ID;
  const sf = normalizeSpaceId(opts.spaceFilter);
  const out: DraftRowView[] = [];
  for (const [key, draft] of Object.entries(snap)) {
    if (!isVisibleOmniboxDraft(key, draft)) continue;
    const { storeId: keyStoreId, isScoped, th, tk, ch, sp } = parseKey(key, primary);
    const storeId = normalizeSpaceId(draft.storeId ?? '') || keyStoreId;
    if (sf && storeId !== sf) continue;
    const space = opts.spacesById?.get(storeId);
    const isShared = Boolean(space ? space.isShared : (isScoped || storeId !== primary));
    const spaceLabel = isShared ? (space?.displayName || storeId) : undefined;
    const o = draft.origin;
    const targetLabel = draft.channelOverride
      ? `> ${draft.channelOverride}`
      : (o?.targetLabel
        || (th ? `Thread #${formatThreadShortId(th)}` : tk ? `Task ${formatThreadShortId(tk)}` : ch || sp?.[1] || 'Omni'));
    const pg = o
      ? (reg.byId.get(o.view) ?? reg.aliasById.get(o.view)?.page)
      : (th ? findDetail(reg, 'thread') : tk ? findDetail(reg, 'task') : defaultNonDrafts(reg));
    const base = pg?.title || o?.viewLabel || o?.view || 'Default';
    const ctx = o?.contextLabel || (o && pg
      ? [pg.scopeParam && o.params[pg.scopeParam], o.params['tab'], o.params['section'], pg.detailParam && o.params[pg.detailParam] && formatThreadShortId(o.params[pg.detailParam]!)]
        .filter((x, i, a): x is string => Boolean(x) && a.indexOf(x) === i).join(' \u00b7 ')
      : '');
    const originLabel = (ctx ? `${base} \u00b7 ${ctx}` : base)
      + (draft.returnedFromTurnId ? ' (returned)' : '')
      + (o && !pg ? ' (unavailable)' : '');
    const atts = draft.attachments;
    const attachmentCount = atts.length;
    const attachmentSummary = atts.map((a) => a.name).join(', ');
    const line = draft.text.replace(/\s+/g, ' ').trim();
    const preview = line || (attachmentCount === 1 ? atts[0]!.name : `${attachmentCount} attachments: ${attachmentSummary}`);
    if (q && !`${draft.text} ${attachmentSummary} ${targetLabel} ${originLabel} ${spaceLabel ?? ''}`.toLowerCase().includes(q)) continue;
    const ts = draft.updatedMs > 0 ? draft.updatedMs : null;
    out.push({
      key, draft, preview, attachmentCount, attachmentSummary, targetLabel, originLabel,
      relTime: ts ? formatRelativeTime(ts, { now, style: 'narrow' }) : '',
      absTime: ts ? formatDate(ts) : '',
      isoTime: ts ? new Date(ts).toISOString() : '',
      ...(draft.returnedFromTurnId ? { returnedFromTurnId: draft.returnedFromTurnId } : {}),
      ...(draft.audience ? { audience: draft.audience } : {}),
      storeId,
      ...(spaceLabel ? { spaceLabel } : {}),
      isShared,
    });
  }
  out.sort((a, b) => b.draft.updatedMs - a.draft.updatedMs || a.key.localeCompare(b.key));
  return out;
}

interface RowNode {
  li: HTMLLIElement; open: HTMLButtonElement; text: HTMLSpanElement;
  att: HTMLSpanElement; attN: HTMLSpanElement; spaceBadge: ImpBadge; badge: ImpBadge;
  orig: HTMLSpanElement; time: HTMLTimeElement; del: HTMLButtonElement;
}

interface PendingDiscard { done: boolean; toast: ImpToast | null; timer?: ReturnType<typeof setTimeout>; finalize: () => void; }

/** Mounts the lazy `workbench.drafts` view with `preserveDom` rows and `0 ms` reversible discard. */
export function mountWorkbenchDrafts(host: HTMLElement, opts: WorkbenchDraftsOptions): void {
  defineBadge(); defineIcon(); defineStateCard();
  const doc = host.ownerDocument;
  ensureCss(doc);
  const toasts = createWorkingToasts(doc, opts.signal);
  const el = <K extends keyof HTMLElementTagNameMap>(t: K, cls: string): HTMLElementTagNameMap[K] => {
    const n = doc.createElement(t); n.className = cls; return n;
  };
  const mkIcon = (name: string): ImpIcon => {
    const i = doc.createElement('imp-icon') as ImpIcon; i.name = name; i.size = 'sm'; return i;
  };

  const root = el('section', 'imp-wb-dr');
  root.dataset['widget'] = 'workbench.drafts';
  root.dataset['part'] = 'scroll';
  root.setAttribute('aria-label', 'Drafts');

  const head = el('div', 'imp-wb-dr-head');
  const qInp = el('input', 'imp-wb-dr-q');
  qInp.type = 'search';
  qInp.dataset['part'] = 'drafts-filter';
  qInp.placeholder = 'Filter drafts\u2026';
  qInp.setAttribute('aria-label', 'Filter drafts');
  const clr = el('button', 'imp-wb-dr-clr');
  clr.type = 'button';
  clr.dataset['action'] = 'clear-drafts-filter';
  clr.textContent = 'Clear';
  clr.hidden = true;
  const cnt = el('span', 'imp-wb-dr-cnt');
  cnt.dataset['part'] = 'drafts-count';
  head.append(qInp, clr, cnt);

  const list = el('ul', 'imp-wb-dr-list');
  list.dataset['part'] = 'drafts-list';
  const empty = doc.createElement('imp-state-card') as ImpStateCard;
  empty.dataset['part'] = 'drafts-empty';
  empty.kind = 'empty';
  empty.icon = 'edit';
  empty.hidden = true;
  root.append(head, list, empty);
  host.replaceChildren(root);

  const nodes = new Map<string, RowNode>();
  const pending = new Set<PendingDiscard>();
  const dropPending = (): void => {
    for (const p of [...pending]) {
      p.done = true;
      if (p.timer !== undefined) clearTimeout(p.timer);
      toasts.dismiss(p.toast);
    }
    pending.clear();
  };
  const flushPending = (): void => {
    if (opts.isPurged?.()) { dropPending(); return; }
    for (const p of [...pending]) p.finalize();
  };

  const discard = (key: string): void => {
    const prev = opts.drafts.get(key);
    if (!isVisibleOmniboxDraft(key, prev)) return;
    const rowEl = nodes.get(key)?.li;
    const nextFocus = (rowEl?.nextElementSibling ?? rowEl?.previousElementSibling)
      ?.querySelector<HTMLElement>('[data-action="resume-draft"]') ?? qInp;
    const hadFocus = Boolean(rowEl && rowEl.contains(doc.activeElement));
    opts.drafts.clear(key);
    opts.onDraftCleared?.(key);
    if (hadFocus && nextFocus.isConnected) nextFocus.focus({ preventScroll: true });

    const entry: PendingDiscard = {
      done: false,
      toast: null,
      finalize() {
        if (entry.done) return;
        entry.done = true;
        if (entry.timer !== undefined) clearTimeout(entry.timer);
        pending.delete(entry);
        if (!opts.isPurged?.()) opts.onFinalizeDiscard?.(key, prev);
      },
    };
    pending.add(entry);
    const dur = opts.undoMs ?? 6000;
    const t = toasts.open('Discarding draft\u2026');
    entry.toast = t;
    toasts.settle(t, {
      title: 'Draft discarded',
      tone: 'neutral',
      durationMs: dur,
      undo: () => {
        if (entry.done || opts.isPurged?.()) return;
        entry.done = true;
        if (entry.timer !== undefined) clearTimeout(entry.timer);
        pending.delete(entry);
        const cur = opts.drafts.get(key);
        const next = cur.text || cur.attachments.length
          ? mergeRestoredDraft(cur, prev.text, prev.attachments, Date.now(), prev.origin, prev.channelOverride)
          : prev;
        opts.drafts.set(key, next);
        opts.drafts.flush();
        opts.onRestoreDraft?.(key, prev);
      },
    });
    if (t && !t.dismissed) {
      t.addEventListener('imp-dismiss', (ev) => {
        const r = (ev as CustomEvent<{ reason?: string }>).detail?.reason;
        if (r !== 'undo') entry.finalize();
      }, { once: true });
    } else {
      entry.timer = setTimeout(() => entry.finalize(), dur);
    }
  };

  const makeRow = (key: string): RowNode => {
    const li = el('li', 'imp-wb-dr-row');
    li.dataset['part'] = 'draft-row';
    li.dataset['draftKey'] = key;
    const open = el('button', 'imp-wb-dr-open');
    open.type = 'button';
    open.dataset['action'] = 'resume-draft';
    open.addEventListener('click', () => opts.onResume(key), { signal: opts.signal });
    const text = el('span', 'imp-wb-dr-text');
    const meta = el('span', 'imp-wb-dr-meta');
    const att = el('span', 'imp-wb-dr-att');
    att.dataset['part'] = 'draft-attachments';
    const attN = el('span', '');
    att.append(mkIcon('paperclip'), attN);
    const spaceBadge = doc.createElement('imp-badge') as ImpBadge;
    spaceBadge.size = 'sm'; spaceBadge.tone = 'accent'; spaceBadge.dataset['part'] = 'draft-space';
    spaceBadge.hidden = true;
    const badge = doc.createElement('imp-badge') as ImpBadge;
    badge.size = 'sm'; badge.tone = 'neutral'; badge.dataset['part'] = 'draft-target';
    const orig = el('span', 'imp-wb-dr-orig');
    orig.dataset['part'] = 'draft-origin';
    const time = el('time', 'imp-wb-dr-time');
    time.dataset['part'] = 'draft-time';
    meta.append(att, spaceBadge, badge, orig, time);
    open.append(text, meta);
    const del = el('button', 'imp-wb-dr-del');
    del.type = 'button';
    del.dataset['action'] = 'discard-draft';
    del.title = 'Discard draft';
    del.append(mkIcon('trash'));
    del.addEventListener('click', () => discard(key), { signal: opts.signal });
    li.append(open, del);
    return { li, open, text, att, attN, spaceBadge, badge, orig, time, del };
  };

  const spacesMap = (): ReadonlyMap<string, SpaceInfo> => {
    const m = new Map<string, SpaceInfo>();
    for (const s of opts.spaces?.peek() ?? []) m.set(s.id, s);
    return m;
  };

  const render = (): void => {
    const q = opts.query.peek();
    if (doc.activeElement !== qInp && qInp.value !== q) qInp.value = q;
    clr.hidden = !q;
    const sf = opts.activeSpaceId?.peek() ?? '';
    const rows = buildDraftRows(opts.drafts.snapshot(), opts.pages.peek(), {
      query: q,
      spaceFilter: sf,
      spacesById: spacesMap(),
      ...(opts.primaryStoreId ? { primaryStoreId: opts.primaryStoreId } : {}),
    });
    cnt.textContent = `${rows.length} ${rows.length === 1 ? 'draft' : 'drafts'}`;
    const keep = new Set<string>();
    rows.forEach((r, idx) => {
      keep.add(r.key);
      let n = nodes.get(r.key);
      if (!n) { n = makeRow(r.key); nodes.set(r.key, n); }
      if (n.text.textContent !== r.preview) n.text.textContent = r.preview;
      n.att.hidden = r.attachmentCount === 0;
      if (r.attachmentCount > 0) {
        n.attN.textContent = String(r.attachmentCount);
        n.att.title = r.attachmentSummary;
        n.att.setAttribute('aria-label', `${r.attachmentCount} ${r.attachmentCount === 1 ? 'attachment' : 'attachments'}: ${r.attachmentSummary}`);
      }
      if (r.isShared && !sf) {
        const lbl = r.spaceLabel ?? r.storeId;
        if (n.spaceBadge.textContent !== lbl) n.spaceBadge.textContent = lbl;
        n.spaceBadge.dataset['storeId'] = r.storeId;
        n.spaceBadge.hidden = false;
      } else {
        n.spaceBadge.hidden = true;
      }
      if (n.badge.textContent !== r.targetLabel) n.badge.textContent = r.targetLabel;
      if (n.orig.textContent !== r.originLabel) n.orig.textContent = r.originLabel;
      n.time.textContent = r.relTime;
      n.time.title = r.absTime;
      n.time.dateTime = r.isoTime;
      n.del.setAttribute('aria-label', `Discard draft: ${r.preview.slice(0, 48)}`);
      if (list.children[idx] !== n.li) list.insertBefore(n.li, list.children[idx] ?? null);
    });
    for (const [k, n] of [...nodes]) if (!keep.has(k)) { n.li.remove(); nodes.delete(k); }
    const isEmpty = rows.length === 0;
    list.hidden = isEmpty;
    empty.hidden = !isEmpty;
    if (isEmpty) {
      empty.title = q.trim() ? 'No matching drafts' : 'No saved drafts';
      empty.description = q.trim()
        ? 'Try a different filter or clear search.'
        : 'Unsent Omnibox messages and attachments appear here automatically.';
    }
  };

  const searchVer = signal(0);
  const filterActive = computed(() => opts.query.value.length > 0);
  const clearFilter = (): void => { qInp.value = ''; opts.setQuery(''); };
  let composing = false;
  qInp.addEventListener('compositionstart', () => { composing = true; }, { signal: opts.signal });
  qInp.addEventListener('compositionend', () => { composing = false; }, { signal: opts.signal });
  qInp.addEventListener('keydown', (ev) => {
    if (ev.key === 'Escape' && !composing && !ev.isComposing && ev.keyCode !== 229 && (ev.metaKey || ev.ctrlKey || ev.altKey || ev.shiftKey)) {
      if (qInp.value) ev.preventDefault();
      return;
    }
    if (!isPlainEscape(ev, composing) || (!qInp.value && !opts.query.peek())) return;
    ev.preventDefault();
    ev.stopPropagation();
    clearFilter();
  }, { signal: opts.signal });
  qInp.addEventListener('input', () => opts.setQuery(qInp.value), { signal: opts.signal });
  clr.addEventListener('click', () => { clearFilter(); qInp.focus({ preventScroll: true }); }, { signal: opts.signal });
  registerPageSearch(root, {
    id: 'workbench.drafts',
    label: 'Search Drafts',
    placeholder: 'Search drafts\u2026',
    emptyText: 'No matching drafts',
    version: searchVer,
    filterActive,
    getFilter: () => opts.query.peek(),
    applyFilter: (q) => { qInp.value = q; opts.setQuery(q); },
    clearFilter,
    getItems: () => buildDraftRows(opts.drafts.snapshot(), opts.pages.peek(), {
      query: opts.query.peek(),
      spaceFilter: opts.activeSpaceId?.peek() ?? '',
      spacesById: spacesMap(),
      ...(opts.primaryStoreId ? { primaryStoreId: opts.primaryStoreId } : {}),
    }).map((r) => ({
      id: r.key,
      label: r.preview,
      description: r.originLabel,
      category: 'Drafts',
      badge: r.isShared ? `${r.spaceLabel ?? r.storeId} \u00b7 ${r.targetLabel}` : r.targetLabel,
      icon: 'edit',
      keywords: [r.attachmentSummary, r.targetLabel, r.originLabel, ...(r.spaceLabel ? [r.spaceLabel] : [])].filter(Boolean),
      onSelect: () => opts.onResume(r.key),
    })),
  }, opts.signal);
  const offSub = opts.drafts.subscribe((reason) => {
    if (reason === 'purge') dropPending();
    render();
    searchVer.value = searchVer.peek() + 1;
  });
  const stopFx = effect(() => {
    void opts.query.value;
    void opts.pages.value;
    void opts.spaces?.value;
    void opts.activeSpaceId?.value;
    untrack(() => { render(); searchVer.value = searchVer.peek() + 1; });
  });
  doc.defaultView?.addEventListener('pagehide', (ev) => { if (!ev.persisted) flushPending(); }, { signal: opts.signal });
  opts.signal.addEventListener('abort', () => { offSub(); stopFx(); flushPending(); }, { once: true });
}
