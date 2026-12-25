// workbench.aux_views — Lazy, domain-free, uniform multi-context auxiliary-view host
// (`hover`, `glance`, `inline`) over shared `[data-imp-aux]` primitives (`specs/workbench.md`).
// Excluded from `boot.js` and `index.js` static closures so cold root boot pays 0 B / 0 requests.
import { MISSING_VALUE as MV } from '@imp/core/format';
import type { ImpClient } from '@imp/core/host/client';
import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpList, type ListActivateDetail, defineList } from '@imp/components/list';
import { type ImpMeter, defineMeter } from '@imp/components/meter';
import type { ImpPopover } from '@imp/components/popover';
import { type ImpRow, defineRow } from '@imp/components/row';
import {
  MAX_AUX_VIEW_ROWS as MAX_R,
  SETTINGS_PAGE_ID,
  type WorkbenchAuxTone as Tone,
  type WorkbenchAuxViewContext as Ctx,
  type WorkbenchAuxViewParadigm as Par,
  type WorkbenchAuxViewRowData as RowData,
  type WorkbenchAuxViewSnapshot as Snap,
  type WorkbenchPageAuxViewDescriptor as AuxDesc,
  type WorkbenchPageDescriptor as PageDesc,
  type WorkbenchPageRuntimeHook as Hook,
  resolvePageAuxView,
} from './pages';

export const AUX_HOST_ATTR = 'data-imp-aux-host';
export const AUX_READY_EVENT = 'imp-aux-ready';

const FB: Record<string, string> = { loading: 'Loading summary…', offline: 'Unavailable offline.', error: 'Summary unavailable.' };
const setOf = (s: string): ReadonlySet<string> => new Set(s.split(','));
const SKIP_A = setOf('button,confirm_gate,form,input,action_bar');
const SKIP_T = setOf('imp-button,imp-confirm-gate,imp-form,imp-field,imp-select,imp-composer,imp-frame,button,iframe');
const TONES = setOf('neutral,accent,ok,warn,danger');
const METRIC_A = setOf('metric_chip,kpi,stat,sparkline,chart');
const DOC_T = setOf('imp-row,imp-kpi,imp-badge,imp-callout');
const isArr = Array.isArray;
const noop = (): void => {};
const isFin = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v);
const isRec = (v: unknown): v is Record<string, unknown> => !!v && typeof v === 'object' && !isArr(v);
const isSem = (t: string): t is 'ok' | 'warn' | 'danger' => t === 'ok' || t === 'warn' || t === 'danger';
const txt = (v: unknown, m = 120): string =>
  typeof v === 'string' ? v.replace(/[\u0000-\u001f\u007f\s]+/g, ' ').trim().slice(0, m) : '';
const toneOf = (v: unknown): Tone => (typeof v === 'string' && TONES.has(v) ? (v as Tone) : 'neutral');
const unb = (s: string): boolean => /\{[^}]*\}/.test(s);
const valOf = (v: unknown, u = ''): string => (isFin(v) ? `${v}${u ? ' ' + u : ''}` : txt(v, 40));
const clamp = (v: number, lo: number, hi: number): number => Math.max(lo, Math.min(hi, v));
const capRows = (n?: number): number => (isFin(n) ? clamp(Math.trunc(n), 1, MAX_R) : MAX_R);
const bPair = (badge: string, badgeTone: Tone) => ({ badge, badgeTone });
const setTxt = (e: Element, s: string): void => { if (e.textContent !== s) e.textContent = s; };
const setAttr = (e: Element, k: string, v: string): void => { if (e.getAttribute(k) !== v) e.setAttribute(k, v); };
const setTone = (e: HTMLElement, t?: string): void => { if (t) e.dataset.tone = t; else delete e.dataset.tone; };
const setBadge = (b: ImpBadge, s: string | undefined, t: Tone): void => {
  if ((b.hidden = !s)) return;
  setAttr(b, 'tone', t);
  b.toggleAttribute('dot', t === 'warn' || t === 'danger');
  setTxt(b, s!);
};
const mk = <T extends HTMLElement = HTMLElement>(d: Document, tag: string, aux = '', hid = false): T => {
  const e = d.createElement(tag) as T;
  if (aux) e.dataset.aux = aux;
  if (hid) e.hidden = true;
  return e;
};
const mkBadge = (d: Document): ImpBadge => {
  const b = mk<ImpBadge>(d, 'imp-badge', '', true);
  b.setAttribute('size', 'sm');
  return b;
};
const stamp = (e: HTMLElement, ctx: Ctx, pid: string, aid?: string): void => {
  Object.assign(e.dataset, { impAux: ctx === 'hover' ? '' : ctx, impAuxHost: 'true', auxContext: ctx, auxPage: pid });
  if (aid) e.dataset.auxId = aid;
};
const onAbort = (s: AbortSignal, fn: () => void): void => s.addEventListener('abort', fn, { once: true });
const bump = (e: HTMLElement, fn?: () => void, ifOpen = true): void => {
  fn?.();
  const p = e.closest?.('imp-popover') as ImpPopover | null | undefined;
  if (p && (!ifOpen || p.open)) p.updatePosition?.();
};
const splitTmpl = (lb: string, tm: string, id = ''): string => {
  if (!tm || unb(tm)) return MV;
  const i = tm.indexOf(':');
  if (i > 0) {
    const h = tm.slice(0, i).trim().toLowerCase(), l = lb.toLowerCase();
    if (!l || h === l || l.startsWith(h) || h.startsWith(l) || (h.length > 1 && id.toLowerCase().split(/[_-]+/).includes(h))) {
      return tm.slice(i + 1).trim() || MV;
    }
  }
  return tm;
};

export interface ProjectDeclarativeAuxOptions {
  readonly title: string;
  readonly maxRows?: number;
  readonly tainted?: boolean;
  readonly offline?: boolean;
}

/**
 * Projects a verified `imp.view@1` or `imp.doc@1` JSON payload into a strictly read-only,
 * `<= 5`-row `WorkbenchAuxViewSnapshot` (drops mutating controls/actions/handlers, renders
 * unresolved bindings and missing values as `'—'`, never emits fake `0` or row callbacks).
 */
export function projectDeclarativeAuxSpec(r: unknown, par: Exclude<Par, 'imp.module@1'>, o: ProjectDeclarativeAuxOptions): Snap {
  const fb = txt(o.title, 48) || 'Summary';
  if (!isRec(r)) return { state: 'error', title: fb, emptyText: 'Invalid summary spec.' };
  const title = txt(r.title, 48) || fb, off = !!o.offline;
  const tnt = !!(o.tainted || r.tainted === true || (isRec(r.capabilities) && r.capabilities.tainted === true));
  let kpi: string | undefined;
  const all: RowData[] = [], seen = new Set<string>();
  const push = (rk: string, lb: string, vl: string, sb?: string, tn?: Tone): void => {
    const label = txt(lb, 64);
    if (!label) return;
    let key = txt(rk, 64) || `row-${all.length}`;
    if (seen.has(key)) key = `${key}-${all.length}`;
    seen.add(key);
    const v = txt(vl, 48), s = txt(sb, 80);
    all.push({
      key, label,
      ...(s && !unb(s) ? { subtitle: s } : {}),
      value: v && !unb(v) ? v : MV,
      ...(tn && tn !== 'neutral' ? { tone: tn } : {}),
    });
  };
  if (par === 'imp.view@1') {
    if (r.v !== 1 || !isArr(r.atoms)) return { state: 'error', title, emptyText: 'Unsupported view spec.' };
    for (const a of r.atoms) {
      if (!isRec(a)) continue;
      const k = txt(a.kind, 32);
      if (!k || SKIP_A.has(k)) continue;
      const id = txt(a.id, 64), l = txt(a.label, 64) || txt(a.title, 64) || id, tm = txt(a.template, 120);
      if (k === 'text') {
        if (txt(a.variant, 24) === 'heading' && !kpi) kpi = tm && !unb(tm) ? tm : l || undefined;
        else push(id, l, splitTmpl(l, tm, id));
      } else if (METRIC_A.has(k)) {
        const u = txt(a.unit, 24), v = valOf(a.value, u);
        push(id, l, v || MV, u && !v ? u : undefined);
      } else if (k === 'kv' && isArr(a.items)) {
        for (const it of a.items) {
          if (!isRec(it)) continue;
          const ik = txt(it.label ?? it.key, 64);
          push(`${id}:${ik}`, ik, valOf(it.value) || MV);
        }
      } else if (l) push(id, l, MV);
    }
  } else {
    if (r.schemaVersion !== 1) return { state: 'error', title, emptyText: 'Unsupported document spec.' };
    const q: unknown[] = [...(isRec(r.root) ? [r.root] : []), ...(isArr(r.nodes) ? r.nodes : [])];
    for (let n = 0; q.length && n < 64;) {
      const nd = q.shift();
      if (!isRec(nd)) continue;
      n++;
      const tg = txt(nd.tag, 40).toLowerCase();
      if (SKIP_T.has(tg)) continue;
      const p = nd.props;
      if (isRec(p) && DOC_T.has(tg)) {
        const l = txt(p.title ?? p.label, 64);
        if (l) {
          const v = valOf(p.value ?? p.text), s = txt(p.subtitle ?? p.description, 80);
          push(txt(nd.id, 64), l, v || (tg === 'imp-row' && s ? s : MV), v ? s : undefined, toneOf(p.tone));
        }
      }
      if (isArr(nd.children)) q.push(...nd.children);
    }
  }
  const rows = all.slice(0, capRows(o.maxRows));
  return {
    state: rows.length || kpi ? 'ready' : off ? 'offline' : 'empty',
    title,
    ...(tnt ? bPair('Read-only', 'warn') : off ? bPair('Offline', 'neutral') : {}),
    ...(kpi ? { kpi } : {}),
    rows,
    ...(all.length > rows.length ? { totalRows: all.length } : {}),
    emptyText: off ? 'Summary unavailable offline.' : 'No summary items.',
    ...(tnt ? { meta: 'Read-only' } : {}),
  };
}

export interface SettingsAuxInput {
  readonly themeId: string;
  readonly scheme: string;
  readonly contrast: string;
  readonly syncPhase: 'live' | 'reconnecting' | 'offline';
  readonly enabledPlugins: number;
  readonly disabledPlugins: number;
  readonly failedPlugins: number;
  readonly overrideCount: number | null;
  readonly pendingRestartCount: number;
}

/** Builds the concise 5-row Settings auxiliary snapshot without loading `settings.js`. */
export function buildSettingsAuxSnapshot(i: SettingsAuxInput): Snap {
  const sp = i.syncPhase, fp = i.failedPlugins, dp = i.disabledPlugins, ov = i.overrideCount;
  const rs = Math.max(0, Math.trunc(i.pendingRestartCount)), act = `${i.enabledPlugins} active`;
  const [sl, st]: [string, Tone] = sp === 'live' ? ['Live', 'ok'] : sp === 'reconnecting' ? ['Syncing', 'warn'] : ['Offline', 'neutral'];
  const ss = [txt(i.scheme, 16), i.contrast && i.contrast !== 'normal' ? `${i.contrast} contrast` : ''].filter(Boolean).join(' · ');
  return {
    state: 'ready',
    title: 'Settings',
    ...(rs > 0 ? bPair('Restart', 'warn') : fp > 0 ? bPair(`${fp} error`, 'danger') : sp === 'offline' ? bPair('Offline', 'neutral') : {}),
    rows: [
      { key: 'theme', label: 'Theme', ...(ss ? { subtitle: ss } : {}), value: txt(i.themeId, 32) || MV, params: { section: 'ui' } },
      { key: 'mode', label: 'Sync mode', badge: sl, tone: st },
      {
        key: 'plugins',
        label: 'Plugins',
        subtitle: fp > 0 ? `${fp} failed${dp > 0 ? ` · ${dp} off` : ''}` : dp > 0 ? `${dp} disabled` : 'All healthy',
        ...(fp > 0 ? { badge: act } : { value: act }),
        tone: fp > 0 ? 'danger' : dp > 0 ? 'neutral' : 'ok',
        params: { section: 'plugins' },
      },
      { key: 'overrides', label: 'Overrides', value: isFin(ov) && ov >= 0 ? String(Math.trunc(ov)) : MV },
      { key: 'restart', label: 'Pending restart', ...(rs > 0 ? { badge: `${rs} key${rs === 1 ? '' : 's'}`, tone: 'warn' } : { value: 'None' }) },
    ],
    actionLabel: 'Open Settings',
  };
}

interface RowSlot { r: ImpRow; tr: HTMLElement; v: HTMLElement; b: ImpBadge; m: ImpMeter | null }

export interface AuxSurfaceHandle {
  readonly element: HTMLElement;
  update(snap: Snap, opts?: { readonly maxRows?: number; readonly readOnly?: boolean; readonly hideFooter?: boolean; readonly defaultTitle?: string }): void;
  dispose(): void;
}

/** Creates one keyed, `preserveDom` `[data-imp-aux]` surface (header + optional summary + `<= 5` hairline rows + single-row footer). */
export function createAuxViewSurface(o: {
  readonly doc: Document;
  readonly context: Ctx;
  readonly pageId: string;
  readonly auxId?: string;
  readonly signal: AbortSignal;
  readonly onNavigate: (params?: Readonly<Record<string, string>>) => void;
  readonly onClose?: () => void;
  readonly onLayout?: () => void;
}): AuxSurfaceHandle {
  defineBadge(); defineButton(); defineList(); defineRow();
  const { doc: d, signal: sg } = o;
  const root = mk(d, 'div');
  root.className = 'imp-wb-aux';
  stamp(root, o.context, o.pageId, o.auxId);
  root.dataset.preserveDom = 'true';

  const hd = mk(d, 'div', 'header'), tw = mk(d, 'div', 'title-wrap'), te = mk(d, 'span', 'title'), hb = mkBadge(d);
  tw.append(te, hb); hd.append(tw);
  const sm = mk(d, 'div', 'summary', true), ke = mk(d, 'span', 'kpi'), se = mk(d, 'span', 'sub');
  sm.append(ke, se);
  const em = mk(d, 'p', 'empty', true);

  const rc = new Map<string, RowSlot>();
  let ro = false, ap: Readonly<Record<string, string>> | undefined, lsig = '', mDef = false;

  const ls = mk<ImpList<RowData>>(d, 'imp-list', 'list', true);
  ls.selection = 'none';
  ls.estimateSize = 36;
  ls.itemKey = (r) => r.key;
  ls.renderItem = (it, _i, st) => {
    let c = rc.get(it.key);
    if (!c) {
      const r = mk<ImpRow>(d, 'imp-row'), tr = mk(d, 'span', 'metric'), v = mk(d, 'span', 'kpi', true), b = mkBadge(d);
      r.setAttribute('data-list-managed', '');
      r.dataset.part = 'aux-row';
      r.dataset.auxKey = it.key;
      tr.dataset.slot = 'trailing';
      tr.append(v, b); r.append(tr);
      rc.set(it.key, (c = { r, tr, v, b, m: null }));
    }
    const { r, tr, v, b } = c, ia = !ro && !!(it.params || it.onActivate), lb = it.label || MV, sb = it.subtitle ?? '', tn = toneOf(it.tone);
    if (r.interactive !== ia) r.interactive = ia;
    if (r.disabled !== st.disabled) r.disabled = st.disabled;
    if (r.title !== lb) r.title = lb;
    if (r.subtitle !== sb) r.subtitle = sb;
    setBadge(b, it.badge, tn);
    if (!(v.hidden = !!it.badge)) {
      setTxt(v, it.value || MV);
      setTone(v, isSem(tn) ? tn : undefined);
    }
    if (isFin(it.meterPct)) {
      if (!mDef) { defineMeter(); mDef = true; }
      let m = c.m;
      if (!m) {
        m = c.m = mk<ImpMeter>(d, 'imp-meter');
        m.min = 0; m.max = 100; m.dataset.part = 'aux-meter';
        tr.append(m);
      }
      const pct = clamp(it.meterPct, 0, 100);
      if (m.value !== pct) m.value = pct;
      m.tone = isSem(tn) ? tn : 'neutral';
      if (m.label !== lb) m.label = lb;
    } else if (c.m) { c.m.remove(); c.m = null; }
    return r;
  };
  ls.addEventListener('imp-activate', (ev: Event) => {
    const it = (ev as CustomEvent<ListActivateDetail<RowData>>).detail?.item;
    if (ro || sg.aborted || !it || (!it.onActivate && !it.params)) return;
    o.onClose?.();
    if (it.onActivate) it.onActivate(); else o.onNavigate(it.params);
  }, { signal: sg });

  // Pure text label (no icon+word combo) keeps footer compact, RTL-safe, and consistent across hosts.
  const ft = mk(d, 'div', 'footer'), me = mk(d, 'span', 'meta', true), ob = mk<ImpButton>(d, 'imp-button');
  ob.variant = 'ghost'; ob.size = 'sm'; ob.dataset.action = 'aux-open';
  ob.addEventListener('imp-action', () => {
    if (!sg.aborted) { o.onClose?.(); o.onNavigate(ro ? undefined : ap); }
  }, { signal: sg });
  ft.append(me, ob);
  root.append(hd, sm, em, ls, ft);

  const update: AuxSurfaceHandle['update'] = (s, u) => {
    if (sg.aborted) return;
    ro = !!u?.readOnly; ap = s.actionParams;
    const t = s.title || u?.defaultTitle || 'Summary', st = s.state ?? (s.rows?.length ? 'ready' : 'empty');
    root.dataset.auxState = st;
    root.dataset.auxReadOnly = String(ro);
    setTxt(te, t);
    setAttr(ls, 'aria-label', `${t} items`);
    setBadge(hb, s.badge, toneOf(s.badgeTone));

    const hk = !!s.kpi, hs = !!s.sub;
    sm.hidden = !hk && !hs; ke.hidden = !hk; se.hidden = !hs;
    if (hk) { setTxt(ke, s.kpi!); ke.title = s.kpi!; setTone(ke, s.kpiTone); }
    if (hs) { setTxt(se, s.sub!); se.title = s.sub!; }

    const rows = st === 'ready' ? (s.rows ?? []).slice(0, capRows(u?.maxRows)) : [];
    let ch = false;
    ls.hidden = !rows.length; em.hidden = !!rows.length;
    if (!rows.length) {
      if (lsig) { lsig = ''; rc.clear(); ls.items = []; ch = true; }
      setTxt(em, s.emptyText || FB[st] || 'Nothing to show.');
    } else {
      const ns = JSON.stringify([ro, rows.map((r) => [r.key, r.label, r.subtitle ?? '', r.value ?? '', r.badge ?? '', r.tone ?? '', r.meterPct ?? null, r.params ?? null, !!r.onActivate])]);
      if (ns !== lsig) {
        lsig = ns;
        const keep = new Set(rows.map((r) => r.key));
        for (const k of rc.keys()) if (!keep.has(k)) rc.delete(k);
        ls.items = rows; ch = true;
      }
    }
    const tot = isFin(s.totalRows) ? Math.trunc(s.totalRows) : rows.length;
    const mt = s.meta || (rows.length && tot > rows.length ? `${rows.length} of ${tot}` : '');
    me.hidden = !mt; setTxt(me, mt);
    ft.hidden = !!(u?.hideFooter || s.hideFooter);
    setTxt(ob, s.actionLabel || `Open ${t}`);
    if (ch || !sm.hidden || !em.hidden) bump(root, o.onLayout);
  };

  const dispose = (): void => { rc.clear(); lsig = ''; root.remove(); };
  onAbort(sg, dispose);
  return { element: root, update, dispose };
}

const sCache = new Map<string, unknown>(), sFly = new Map<string, Promise<unknown>>();

async function loadSpec(cl: ImpClient, u: string, sg: AbortSignal): Promise<unknown> {
  if (!cl.isPluginAssetUrl(u)) throw new Error('disallowed specUrl');
  if (sCache.has(u)) return sCache.get(u);
  let p = sFly.get(u);
  if (!p) {
    p = (async () => {
      const r = await cl.fetch(u, { method: 'GET', headers: { Accept: 'application/json' } });
      if (!r.ok) throw new Error(`HTTP ${r.status}`);
      const t = await r.text();
      if (t.length > 65536) throw new Error('spec exceeds size limit');
      const j = JSON.parse(t) as unknown;
      if (sCache.size >= 32) { const k = sCache.keys().next().value; if (k !== undefined) sCache.delete(k); }
      sCache.set(u, j);
      return j;
    })().finally(() => { sFly.delete(u); });
    sFly.set(u, p);
  }
  if (sg.aborted) throw new DOMException('Aborted', 'AbortError');
  return p;
}

export interface MountWorkbenchAuxViewOptions {
  readonly container: HTMLElement;
  readonly pageId: string;
  readonly context: Ctx;
  readonly pages: ReadonlySignal<readonly PageDesc[]>;
  readonly pageHooks: ReadonlySignal<ReadonlyMap<string, Hook>>;
  readonly disabledPlugins: ReadonlySignal<readonly string[]>;
  readonly syncPhase: ReadonlySignal<'live' | 'reconnecting' | 'offline'>;
  readonly client: ImpClient;
  readonly signal: AbortSignal;
  readonly navigate: (pageId: string, params?: Readonly<Record<string, string>>) => void;
  readonly ensurePlugin?: (pageId: string) => void;
  readonly settingsSignals?: {
    readonly theme: ReadonlySignal<{ readonly id: string; readonly scheme: string; readonly contrast: string }>;
    readonly entries: ReadonlySignal<readonly { readonly name: string }[]>;
    readonly failed: ReadonlySignal<readonly string[]>;
    readonly snap: ReadonlySignal<{ readonly file?: { readonly overrideCount?: number } | null } | null>;
    readonly restart: ReadonlySignal<number>;
  };
  readonly isFirstPartyPlugin?: (plugin: string) => boolean;
  readonly close?: () => void;
  readonly onLayout?: () => void;
  readonly hideFooter?: boolean;
}

/**
 * Mounts the declared `[[ui.pages.aux_views]]` entry for `(pageId, context)` inside `container`.
 * Refuses recursive mounts inside an existing `[data-imp-aux-host]`, drops immediately when the
 * owning plugin is disabled, enforces Ring 1-only `imp.module@1` and read-only clamping on
 * non-first-party/tainted aux views, and lazily loads declarative `specUrl` or plugin hooks.
 */
export function mountWorkbenchAuxView(o: MountWorkbenchAuxViewOptions): () => void {
  const { container: ct, pageId, context, signal: os } = o;
  if (os.aborted || ct.hasAttribute(AUX_HOST_ATTR) || ct.parentElement?.closest?.(`[${AUX_HOST_ATTR}]`)) return noop;

  const ac = new AbortController(), sg = ac.signal, ab = (): void => ac.abort(), d = ct.ownerDocument;
  onAbort(os, ab);
  const sf = createAuxViewSurface({
    doc: d, context, pageId, signal: sg,
    onNavigate: (p) => o.navigate(pageId, p),
    ...(o.close ? { onClose: o.close } : {}),
    ...(o.onLayout ? { onLayout: o.onLayout } : {}),
  });
  ct.replaceChildren(sf.element);

  const pushed = signal<Snap | null>(null);
  const sp = signal<{ u: string; s: 'l' | 'o' | 'e'; d?: unknown } | null>(null);
  let hFn: Hook['renderAuxView'], hKey = '', hAc: AbortController | null = null, hOff: (() => void) | null = null;
  let cBox: HTMLElement | null = null, reqU = '', prom = '', rdy = false;

  const stopHk = (): void => {
    hAc?.abort(); hAc = null;
    if (hOff) { try { hOff(); } catch { /* ignore */ } hOff = null; }
    if (cBox) {
      cBox.remove(); cBox = null;
      if (!sg.aborted && sf.element.parentNode !== ct) ct.replaceChildren(sf.element);
    }
    hFn = undefined; hKey = '';
  };
  const ready = (): void => {
    if (rdy || sg.aborted) return;
    rdy = true;
    ct.dispatchEvent(new CustomEvent(AUX_READY_EVENT, { bubbles: true, detail: { pageId, context } }));
  };

  const stopEff = effect(() => {
    if (sg.aborted) return;
    const dis = o.disabledPlugins.value, pgs = o.pages.value, pg = pgs.find((p) => p.id === pageId);
    const aux: AuxDesc | undefined = pg && (pg.plugin === 'workbench' || !dis.includes(pg.plugin)) ? resolvePageAuxView(pg, context) : undefined;
    const fp = !!pg && !!aux && (pg.plugin === 'workbench' || (pg.builtin !== false && pg.mode === 'module' && (o.isFirstPartyPlugin?.(pg.plugin) ?? true)));
    const ph = o.syncPhase.value, off = ph === 'offline';
    if (!pg || !aux || (aux.paradigm === 'imp.module@1' && (!fp || aux.tainted))) {
      untrack(() => {
        stopHk();
        if (context === 'hover') o.close?.();
        else sf.update({ state: 'empty', title: pageId, emptyText: 'View summary unavailable.', hideFooter: true }, { readOnly: true, hideFooter: true });
      });
      return;
    }

    const ro = !fp || aux.tainted, dt = aux.title || pg.title, ds = sf.element.dataset;
    Object.assign(ds, { auxId: aux.id, auxParadigm: aux.paradigm, auxPlugin: pg.plugin });
    if (aux.tainted) ds.auxTainted = 'true'; else delete ds.auxTainted;

    const hk = ro ? undefined : o.pageHooks.value.get(pg.id), key = `${pg.plugin}:${pg.id}:${aux.id}`;
    let sn: Snap | null = null;
    if (pg.id === SETTINGS_PAGE_ID && pg.plugin === 'workbench' && o.settingsSignals) {
      const ss = o.settingsSignals, th = ss.theme.value, dSet = new Set(dis), es = ss.entries.value, oc = ss.snap.value?.file?.overrideCount;
      sn = buildSettingsAuxSnapshot({
        themeId: th.id, scheme: th.scheme, contrast: th.contrast, syncPhase: ph,
        enabledPlugins: es.length ? es.filter((e) => !dSet.has(e.name)).length : new Set(pgs.map((p) => p.plugin)).size,
        disabledPlugins: dis.length,
        failedPlugins: ss.failed.value.filter((n) => !dSet.has(n)).length,
        overrideCount: typeof oc === 'number' ? oc : null,
        pendingRestartCount: ss.restart.value,
      });
    } else sn = hk?.auxData ? hk.auxData.value : hk?.getAuxData?.(context) ?? null;

    const pv = pushed.value;
    sn ||= pv;

    // Trigger lazy on-demand hook enrichment (e.g. lazy-entry plugins pushing via `ctx.update`).
    const rf = ro ? undefined : hk?.renderAuxView;
    if (rf !== hFn || (rf && hKey !== key)) {
      untrack(() => {
        stopHk(); pushed.value = null;
        if (!rf) return;
        hFn = rf; hKey = key;
        const ha = (hAc = new AbortController()), bx = mk(d, 'div');
        stamp(bx, context, pg.id, aux.id);
        const ret = rf(bx, {
          context, page: pg, aux, signal: ha.signal, readOnly: ro,
          close: () => o.close?.(),
          navigate: (p) => { o.close?.(); o.navigate(pg.id, p); },
          update: (nx) => { if (!ha.signal.aborted && !sg.aborted) pushed.value = nx; },
        });
        if (typeof ret === 'function') hOff = ret;
        if (bx.childNodes.length && !ha.signal.aborted) {
          cBox = bx; ct.replaceChildren(bx); bump(bx, o.onLayout, false); ready();
        }
      });
    }
    if (cBox) return;
    sn ||= pushed.peek();

    // Lazily promote an unloaded first-party module plugin only when its aux view is opened.
    if (!sn && !(hk?.auxData || hk?.getAuxData || hk?.renderAuxView) && fp && pg.plugin !== 'workbench' && !off && prom !== pg.id) {
      prom = pg.id;
      untrack(() => o.ensurePlugin?.(pg.id));
    }

    // Declarative `specUrl` source for `imp.view@1` / `imp.doc@1` (kept while live hook loads).
    const cs = sp.value, u = aux.specUrl;
    if ((!sn || sn.state === 'loading') && (aux.paradigm === 'imp.view@1' || aux.paradigm === 'imp.doc@1') && u) {
      if (cs?.u === u) {
        if (cs.s === 'o') sn = projectDeclarativeAuxSpec(cs.d, aux.paradigm, { title: dt, maxRows: aux.maxRows, tainted: aux.tainted, offline: off });
        else if (cs.s === 'e' && !sn) sn = { state: off ? 'offline' : 'error', title: dt, emptyText: off ? 'Summary unavailable offline.' : 'Could not load summary.' };
      } else if (reqU !== u) {
        reqU = u;
        untrack(() => {
          if (sCache.has(u)) { sp.value = { u, s: 'o', d: sCache.get(u) }; return; }
          if (off) { sp.value = { u, s: 'e' }; return; }
          sp.value = { u, s: 'l' };
          void loadSpec(o.client, u, sg).then(
            (data) => { if (!sg.aborted) sp.value = { u, s: 'o', d: data }; },
            () => { if (!sg.aborted) sp.value = { u, s: 'e' }; },
          );
        });
      }
    }

    const fin: Snap = sn ?? {
      state: off ? 'offline' : 'loading', title: dt,
      ...(aux.tainted ? bPair('Read-only', 'warn') : {}),
      emptyText: FB[off ? 'offline' : 'loading']!,
      actionLabel: `Open ${pg.title}`,
    };
    untrack(() => {
      sf.update(fin, { maxRows: aux.maxRows, readOnly: ro, defaultTitle: dt, ...(o.hideFooter !== undefined ? { hideFooter: o.hideFooter } : {}) });
      if (fin.state !== 'loading') ready();
    });
  }, { signal: sg });

  onAbort(sg, () => { os.removeEventListener('abort', ab); stopHk(); });
  return () => { if (!sg.aborted) { stopEff(); ab(); } };
}
