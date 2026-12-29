// workbench.aux_views — Lazy, domain-free, uniform multi-context auxiliary-view host
// (`hover`, `glance`, `inline`) over shared `[data-imp-aux]` primitives (`specs/workbench.md`).
// Excluded from `boot.js` and `index.js` static closures so cold root boot pays 0 B / 0 requests.
import { MISSING_VALUE as MV } from '@imp/core/format';
import { type CommandContext, type CommandSpec, mintClientOpId } from '@imp/core/dispatch';
import type { ConfirmIntent } from '@imp/core/doors';
import type { ImpClient } from '@imp/core/host/client';
import type { JsonObject } from '@imp/core/mount';
import { type ReadonlySignal, effect, signal, untrack } from '@imp/core/reactive';
import { type ImpBadge, defineBadge } from '@imp/components/badge';
import { type ImpButton, defineButton } from '@imp/components/button';
import { type ImpList, type ListActivateDetail, defineList } from '@imp/components/list';
import { type ImpMeter, defineMeter } from '@imp/components/meter';
import type { ImpPopover } from '@imp/components/popover';
import { type ImpRow, defineRow } from '@imp/components/row';
import type { WorkingToastScope } from '@imp/components/toast';
import {
  type LinkedWorkbenchInfo,
  MAX_AUX_VIEW_ROWS as MAX_R,
  SETTINGS_PAGE_ID,
  type SpaceHealthState,
  type SpaceInfo,
  type WorkbenchAuxTone as Tone,
  type WorkbenchAuxViewContext as Ctx,
  type WorkbenchAuxViewParadigm as Par,
  type WorkbenchAuxViewRowData as RowData,
  type WorkbenchAuxViewSnapshot as Snap,
  type WorkbenchPageAuxViewDescriptor as AuxDesc,
  type WorkbenchPageDescriptor as PageDesc,
  type WorkbenchPageRuntimeHook as Hook,
  resolvePageAuxView,
  sanitizeLinkedWorkbenchUrl,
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

type CuConfirm = ReturnType<NonNullable<CommandSpec['confirm']>>;

export interface ComputerHostOpts {
  readonly client: ImpClient;
  readonly basePath: string;
  readonly rpcBase?: string;
  readonly toasts: WorkingToastScope;
  readonly off: () => boolean;
  readonly params: () => Record<string, unknown>;
  readonly setParams: (p: { readonly session?: string; readonly inspect?: string }) => void;
  readonly chords: () => JsonObject;
  readonly push: (bump: boolean, snap?: JsonObject) => void;
  readonly onUnauth: () => void;
}

export interface ComputerHost {
  run(cmd: string, args: Record<string, unknown>, ctx: CommandContext): Promise<unknown>;
  confirm(cmd: string, args: Record<string, unknown>, ctx: CommandContext): CuConfirm;
  resolveConfirm(intent: ConfirmIntent): ConfirmIntent | null;
  wipe(): void;
}

type ArmedAp = { readonly g: number; readonly id: string; readonly ti: string; readonly pr: string; shown: boolean };

const CU_RE = /^cs-[0-9a-f]{12}$/;
const CU_ENTRY_RE = /^[0-9a-f]{16}\/(?:[0-9a-f]{32}\/)?ui\/dist\/[A-Za-z0-9._/-]+\.m?js$/;
const CU_TOK_KEY = '__cu_tok';
const CU_RELOAD_MS = 10_000;

/**
 * Lazy runner and sealed-confirm cache for human-only `computer.*` host commands
 * (specs/computer-use.md). Loaded on first dispatch so cold `/` pays 0 B / 0 requests.
 */
export function createComputerHost(o: ComputerHostOpts): ComputerHost {
  const S = new Map<string, [string, string, string]>(),
    A = new Map<string, [string, string]>(),
    P = new Map<string, ArmedAp>(),
    R = new WeakMap<object, number>(),
    C = new WeakMap<CommandContext, [number, string, string, ArmedAp?]>(),
    pfx = `${o.basePath.replace(/^https?:\/\/[^/]+/, '').replace(/\/+$/, '')}/plugin-assets/computer/`,
    T = (v: unknown): string => typeof v === 'string' ? v.trim() : '',
    apId = (v: unknown): string =>
      typeof v === 'string' && v.length > 0 && v.length <= 128 && v === v.trim() && !/[\x00-\x1f\x7f-\x9f]/.test(v) ? v : '',
    fail = (m: string): never => { throw new Error(m); },
    wipe = (): void => { gen++; S.clear(); A.clear(); P.clear(); last = ''; },
    guard = (c: CommandContext, humanOnly = false): void => {
      if (c.source === 'pointer' || c.source === 'keyboard' || c.source === 'omnibox') return;
      if (humanOnly || c.source !== 'frame') fail('Forbidden source');
      const tg = c.target as { srcUrl?: unknown; srcHtml?: unknown; srcModule?: unknown; protocol?: unknown } | null;
      const raw = T(tg?.srcUrl);
      if (!raw || tg?.srcHtml != null || tg?.srcModule != null || tg?.protocol !== 'imp' || !o.client.isPluginAssetUrl(raw)) fail('Forbidden frame');
      const u = raw.replace(/^https?:\/\/[^/]+/, '');
      if (!u.startsWith(pfx) || !CU_ENTRY_RE.test(u.slice(pfx.length))) fail('Forbidden frame');
    },
    sid = (a: Record<string, unknown>): string => {
      const ex = T(a['session_id']);
      if (ex) return CU_RE.test(ex) ? ex : '';
      for (const c of [T(o.params()['session']), last]) if (CU_RE.test(c) && (!S.size || S.has(c))) return c;
      return S.keys().next().value ?? '';
    },
    put = (x: unknown): void => {
      if (!isRec(x)) return;
      const i = T(x['session_id']), t = isRec(x['target']) ? x['target'] : {};
      if (CU_RE.test(i)) S.set(i, [T(x['backend']) || 'browser', T(x['state']), T(t['url']) || T(t['title']) || i]);
    },
    req = async (p: string, b?: unknown, sc?: boolean, sig?: AbortSignal): Promise<Record<string, unknown>> => {
      if (o.off()) fail(sc ? 'Input rejected' : 'Offline');
      const g = gen;
      const gCfg = (globalThis as Record<string, unknown>)['__impDirectStoreConfig'];
      const isStatic = typeof document !== 'undefined' && Boolean(document.querySelector?.('meta[name="imp-static-shell"][content="1"]'));
      if (gCfg || isStatic) {
        const ds = await import('./direct_store.js');
        const binding = ds.getDirectStoreBinding(o.client) ?? (isStatic ? await ds.resolveDirectStoreBinding(o.client, { probe: true, basePath: o.client.baseUrl }, sig) : null);
        if (binding) {
          let cmdKind = 'refresh_frame';
          let args: Record<string, unknown> = isRec(b) ? { ...b } : {};
          if (p === 'pause-all') cmdKind = 'pause_all';
          else if (p.startsWith('sessions/') && p.endsWith('/control')) {
            cmdKind = 'control';
            args = { ...args, session_id: p.slice(9, -8) };
          } else if (p.startsWith('sessions/') && p.endsWith('/input')) {
            cmdKind = 'takeover_input';
            args = { ...args, session_id: p.slice(9, -6) };
          } else if (p.startsWith('sessions/') && p.endsWith('/a11y')) {
            cmdKind = 'a11y';
            args = { ...args, session_id: decodeURIComponent(p.slice(9, -5)) };
          } else if (p.startsWith('approvals/') && p.endsWith('/resolve')) {
            cmdKind = args['answer'] === 'approve' ? 'approve' : 'deny';
            args = { ...args, approval_id: decodeURIComponent(p.slice(10, -8)) };
          }
          try {
            let out: unknown;
            if (cmdKind === 'refresh_frame' && !args['session_id'] && !args['capture']) {
              const { result } = await ds.directStoreRead<Record<string, unknown>>(
                o.client,
                binding,
                { Snapshot: { reads: [{ Nodes: { tags: ['computer_session'], limit: 20 } }, { Nodes: { tags: ['inbox', 'status:pending'], limit: 20 } }] } },
                { ...(sig ? { signal: sig } : {}) },
              );
              const snap = isRec(result['Snapshot']) ? result['Snapshot'] : {};
              const results = isArr(snap['results']) ? snap['results'] : [];
              const rawSessions = isRec(results[0]) && isArr(results[0]['Nodes']) ? results[0]['Nodes'] : [];
              const rawApprovals = isRec(results[1]) && isArr(results[1]['Nodes']) ? results[1]['Nodes'] : [];
              const { renderBase } = ds.resolveStoreEntry(binding);
              const sessions = rawSessions
                .filter((n): n is Record<string, unknown> => isRec(n) && n['deleted'] !== true && isRec(n['body']))
                .map((n) => {
                  const b = n['body'] as Record<string, unknown>;
                  const sidVal = T(b['session_id']) || T(n['id']).replace(/^cu:/, '');
                  const blobSha = T(b['latest_frame_blob_id']);
                  const rawFu = T(b['frame_url']);
                  const blobSeg = `${ds.STORE_V1}/blobs/`;
                  const safeFu = (() => {
                    const idx = rawFu.indexOf(blobSeg);
                    if (idx < 0) return '';
                    const prefix = rawFu.slice(0, idx);
                    if (prefix !== '' && !/^(?:\/[A-Za-z0-9._-]+)*\/stores\/[^/?#]+$/.test(prefix)) return '';
                    return /^[a-f0-9]{64}(?:[?#].*)?$/i.test(rawFu.slice(idx + blobSeg.length)) ? rawFu : '';
                  })();
                  const frameUrl = b['tainted'] === true
                    ? ''
                    : /^[a-f0-9]{64}$/i.test(blobSha)
                      ? `${renderBase}${blobSeg}${encodeURIComponent(blobSha)}`
                      : safeFu;
                  return { ...b, session_id: sidVal, frame_url: frameUrl };
                });
              const approvals = rawApprovals
                .filter((n): n is Record<string, unknown> => {
                  if (!isRec(n) || n['deleted'] === true || !isRec(n['body'])) return false;
                  const b = n['body'] as Record<string, unknown>;
                  const k = T(b['inbox_kind']) || T(b['kind']);
                  return k === 'computer_approval' || k === 'computer_use' || 'approval_id' in b || 'session_id' in b;
                })
                .map((n) => {
                  const b = n['body'] as Record<string, unknown>;
                  return {
                    ...b,
                    approval_id: T(b['approval_id']) || T(n['id']),
                    node_version: typeof n['version'] === 'number' && Number.isSafeInteger(n['version']) ? n['version'] : 0,
                  };
                });
              out = { sessions, approvals };
            } else if (cmdKind === 'approve' || cmdKind === 'deny') {
              const id = T(args['id']) || T(args['approval_id']) || T(args['request_id']);
              if (!id) throw Object.assign(new Error('Missing approval id'), { status: 400 });
              const ver = typeof args['node_version'] === 'number' && Number.isSafeInteger(args['node_version']) ? args['node_version'] : undefined;
              const res = await ds.respondApprovalDirect(o.client, binding, {
                id,
                decision: cmdKind === 'approve' ? 'allow_once' : 'deny',
                ...(ver !== undefined ? { nodeVersion: ver } : {}),
                ...(sig ? { signal: sig } : {}),
              });
              if (!res.ok) throw Object.assign(new Error(res.message ?? 'Approval failed'), { status: res.status, ...(res.code ? { code: res.code } : {}) });
              out = { ok: true, id, decision: cmdKind, headSeq: res.headSeq };
            } else {
              const door: 'read' | 'two_way' | 'one_way' =
                cmdKind === 'refresh_frame' || cmdKind === 'a11y' ? 'read' : cmdKind === 'stop_session' ? 'one_way' : 'two_way';
              const res = await ds.dispatchAgentCommand(o.client, binding, {
                op: `computer.${cmdKind}`,
                door,
                params: args,
                ...(sig ? { signal: sig } : {}),
              });
              out = res.result;
            }
            if (g !== gen) fail(sc ? 'Input rejected' : 'Session expired');
            return isRec(out) ? out : {};
          } catch (e) {
            const st = isRec(e) && typeof e['status'] === 'number' ? e['status'] : 0;
            if (st === 401) { o.onUnauth(); fail(sc ? 'Input rejected' : 'Unauthorized'); }
            if (st === 403) wipe();
            if (sc) fail('Input rejected');
            throw e;
          }
        }
      }
      const rpcBase = typeof o.rpcBase === 'string' ? o.rpcBase.trim().replace(/\/+$/, '') : '';
      if (!rpcBase) fail(sc ? 'Input rejected' : 'Command transport unavailable');
      let r: Response;
      try {
        r = await o.client.fetch(`${rpcBase}/${p}`, {
          method: b ? 'POST' : 'GET', cache: 'no-store', ...(sig && { signal: sig }),
          ...(b ? { headers: { 'Content-Type': 'application/json' }, body: JSON.stringify(b) } : {}),
        });
      } catch (e) {
        if (sc) fail('Input rejected');
        throw e;
      }
      if (g !== gen) fail(sc ? 'Input rejected' : 'Session expired');
      if (r.status === 401) { o.onUnauth(); fail(sc ? 'Input rejected' : 'Unauthorized'); }
      const d: unknown = await r.json().catch(() => null);
      if (g !== gen) fail(sc ? 'Input rejected' : 'Session expired');
      if (r.status === 403 || (r.status === 404 && isRec(d) && d['disabled'] === true)) wipe();
      if (!r.ok) {
        if (sc) fail('Input rejected');
        const m = (isRec(d) && T(d['error'])) || `HTTP ${r.status}`;
        fail(r.status === 403 && !/403|forbidden|permission denied/i.test(m) ? `Forbidden: ${m}` : m);
      }
      return isRec(d) ? d : {};
    },
    ctl = async (i: string, action: string, c: CommandContext): Promise<Record<string, unknown>> => {
      if (!i) fail('No active session');
      const g = gen, hf = c.source !== 'frame', w = hf ? o.toasts.open('Updating…') : null;
      try {
        const d = await req(`sessions/${i}/control`, { action }, false, c.signal);
        if (g === gen) {
          if (action === 'stop') {
            S.delete(i);
            if (last === i) last = '';
            if (T(o.params()['session']) === i) o.setParams({ session: '' });
          } else put(d['session']);
          if (hf) o.push(true);
        }
        if (w) o.toasts.settle(w, { title: `Session ${action}`, tone: 'ok', durationMs: 3000 });
        return d;
      } catch (e) {
        if (w) o.toasts.settle(w, { title: e instanceof Error ? e.message : String(e), tone: 'danger', durationMs: 4500 });
        throw e;
      }
    },
    ap = async (a: Record<string, unknown>, answer: string, c: CommandContext): Promise<Record<string, unknown>> => {
      const i = apId(a['approval_id']) || fail('Invalid approval_id'), g = gen,
        d = await req(`approvals/${encodeURIComponent(i)}/resolve`, { answer }, false, c.signal);
      if (g === gen) { A.delete(i); if (c.source !== 'frame') o.push(true); }
      return d;
    };
  let last = '', gen = 0;
  return {
    wipe,
    confirm(k, a, c) {
      guard(c);
      if (k === 'stop_session') {
        const i = sid(a), s = S.get(i) ?? fail('Session not cached');
        C.set(c, [gen, k, i]);
        return { title: `Stop ${s[0]} session?`, summary: `Close ${i} (${s[2]}) and release inputs.`, target: i, actionLabel: 'Stop session', tone: 'danger' };
      }
      if (k !== 'approve') fail('Unknown command');
      if (c.signal.aborted) fail('Aborted');
      const i = apId(a['approval_id']) || fail('Invalid approval_id'),
        p = A.get(i) ?? fail('Approval not cached'),
        tok = mintClientOpId(),
        arm: ArmedAp = { g: gen, id: i, ti: p[0], pr: p[1], shown: false };
      if (P.size >= 16) { const old = P.keys().next().value; if (old !== undefined) P.delete(old); }
      P.set(tok, arm);
      c.signal.addEventListener('abort', () => { P.delete(tok); }, { once: true });
      C.set(c, [gen, k, i, arm]);
      return { title: p[0], summary: p[1] || p[0], target: i, actionLabel: 'Approve', tone: 'warn', details: [{ key: CU_TOK_KEY, value: tok }] };
    },
    resolveConfirm(intent) {
      if (intent.commandId !== 'computer.approve' || intent.caller.tainted) return null;
      const tok = intent.details?.find((d) => d.key === CU_TOK_KEY)?.value;
      if (!tok) return null;
      const arm = P.get(tok);
      P.delete(tok);
      if (!arm || arm.g !== gen || arm.shown || !apId(intent.target) || intent.target !== arm.id) return null;
      const cur = A.get(arm.id);
      if (!cur || cur[0] !== arm.ti || cur[1] !== arm.pr) return null;
      arm.shown = true;
      const { details, ...rest } = intent;
      const kept = details?.filter((d) => d.key !== CU_TOK_KEY);
      return Object.freeze({
        ...rest,
        title: arm.ti,
        summary: arm.pr || arm.ti,
        ...(kept?.length ? { details: Object.freeze(kept) } : {}),
      });
    },
    async run(k, a, c) {
      guard(c, k === 'pause_all');
      const g = gen, hf = c.source !== 'frame', sg = c.signal;
      if (k === 'stop_session' || k === 'approve') {
        const cf = C.get(c), want = k === 'stop_session' ? sid(a) : apId(a['approval_id']);
        C.delete(c);
        if (!cf || cf[0] !== g || cf[1] !== k || cf[2] !== want) return fail('Confirmation expired');
        if (k === 'approve') {
          const arm = cf[3], cur = A.get(want);
          if (!arm?.shown || !cur || cur[0] !== arm.ti || cur[1] !== arm.pr) fail('Confirmation expired');
        }
      }
      if (k === 'refresh_frame') {
        const i = T(a['session_id']);
        if (CU_RE.test(i)) { last = i; if (a['select'] === true) o.setParams({ session: i }); }
        const d = await req('sessions', 0, false, sg);
        S.clear(); A.clear();
        if (isArr(d['sessions'])) d['sessions'].forEach(put);
        const aps: JsonObject[] = [];
        if (isArr(d['approvals'])) for (const x of d['approvals']) {
          if (!isRec(x)) continue;
          const id = apId(x['approval_id']);
          if (!id) continue;
          const rt = x['title'], rp = x['prompt'],
            ti = typeof rt === 'string' && rt.trim() ? rt : 'Confirm action',
            pr = typeof rp === 'string' && rp.trim() ? rp : '',
            as = T(x['session_id']);
          A.set(id, [ti, pr]);
          aps.push({ approval_id: id, session_id: CU_RE.test(as) ? as : null, title: ti.slice(0, 180), prompt: pr.slice(0, 320) });
        }
        if (aps.length > 20) {
          const cur = sid(a);
          aps.sort((x, y) => +(y['session_id'] === cur) - +(x['session_id'] === cur));
        }
        if (!hf && !sg.aborted && d['cap_extended'] === 0 && c.target && typeof c.target === 'object') {
          const now = Date.now(), tg = c.target as { reload?: unknown };
          if (typeof tg.reload === 'function' && now - (R.get(c.target) ?? -Infinity) >= CU_RELOAD_MS) {
            R.set(c.target, now);
            (tg.reload as () => void).call(c.target);
          }
        }
        const out = { ...d, ...(isArr(d['approvals']) && { approvals: aps.slice(0, 20) }), chords: o.chords() } as JsonObject;
        if (hf) o.push(true, out);
        return out;
      }
      if (k === 'pause_all') {
        await req('pause-all', {}, false, sg).catch(noop);
        if (g === gen) o.push(true);
        return {};
      }
      if (k === 'pause') {
        const i = sid(a);
        if (i) return ctl(i, 'pause', c);
        const d = await req('pause-all', {}, false, sg);
        if (hf) o.push(true);
        return d;
      }
      if (k === 'toggle_takeover') {
        const i = sid(a), s = S.get(i);
        return ctl(i, a['action'] === 'takeover' ? 'takeover' : s?.[1] && s[1] !== 'active' ? 'resume' : s?.[0] === 'host' ? 'pause' : 'takeover', c);
      }
      if (k === 'resume' || k === 'stop_session') return ctl(sid(a), k === 'resume' ? k : 'stop', c);
      if (k === 'takeover_input') {
        const i = sid(a), events = a['events'];
        return i && isArr(events) && events.length > 0 && events.length <= 16 ? req(`sessions/${i}/input`, { events }, true, sg) : fail('Input rejected');
      }
      if (k === 'approve' || k === 'deny') return ap(a, k, c);
      if (k === 'toggle_a11y_inspector') {
        const cur = /^(1|true|a11y)$/.test(T(o.params()['inspect'])), open = typeof a['open'] === 'boolean' ? a['open'] : !cur, i = a['fetch'] === true ? sid(a) : '';
        if (open !== cur) o.setParams({ inspect: open ? '1' : '' });
        return i ? req(`sessions/${i}/a11y`, 0, false, sg) : { ok: true, open };
      }
      return fail('Unknown command');
    },
  };
}

export interface SpaceFilterOverlayOptions {
  readonly anchor: HTMLElement;
  readonly spaces: readonly SpaceInfo[];
  readonly linkedWorkbenches: readonly LinkedWorkbenchInfo[];
  readonly activeSpaceId: string;
  readonly viewportWidth?: number;
  readonly isCoarseTouch?: boolean;
  readonly onSelectSpace: (spaceId: string) => void;
  readonly onOpenLinkedWorkbench?: (link: LinkedWorkbenchInfo) => void;
  readonly onManageSpaces?: () => void;
  readonly onClose?: () => void;
  readonly signal?: AbortSignal;
}

export interface SpaceFilterOverlayHandle {
  readonly element: HTMLElement;
  close(): void;
}

const SPACE_CSS = `@layer widgets{
.imp-wb-sp-list{display:flex;flex-direction:column;min-inline-size:220px;max-inline-size:320px;padding:var(--imp-space-1);gap:2px}
.imp-wb-sp-row,.imp-wb-sp-link{display:flex;align-items:center;gap:var(--imp-space-2);min-block-size:36px;padding:0 var(--imp-space-2);border:0;border-radius:var(--imp-radius-xs);background:transparent;color:var(--imp-fg);font:inherit;font-size:var(--imp-fs-sm);text-align:start;text-decoration:none;cursor:pointer;box-sizing:border-box}
.imp-wb-sp-row[data-active="true"]{background:var(--imp-state-selected,var(--imp-state-hover));font-weight:500}
.imp-wb-sp-row:hover,.imp-wb-sp-link:hover,.imp-wb-sp-row:focus-visible,.imp-wb-sp-link:focus-visible{background:var(--imp-state-hover);outline:none}
.imp-wb-sp-main{flex:1 1 auto;min-inline-size:0;display:flex;flex-direction:column}
.imp-wb-sp-name{overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.imp-wb-sp-sub{font-size:var(--imp-fs-xs);color:var(--imp-fg-muted);overflow:hidden;text-overflow:ellipsis;white-space:nowrap}
.imp-wb-sp-div{height:1px;margin:var(--imp-space-1) 0;background:var(--imp-border-subtle)}
.imp-wb-sp-hdr{padding:var(--imp-space-1) var(--imp-space-2);font-size:var(--imp-fs-xs);font-weight:600;color:var(--imp-fg-muted)}
@media (any-pointer:coarse){.imp-wb-sp-row,.imp-wb-sp-link{min-block-size:44px}}
}`;
const spaceStyled = new WeakSet<Document>();
function ensureSpaceOverlayCss(doc: Document): void {
  if (spaceStyled.has(doc)) return;
  const C = doc.defaultView?.CSSStyleSheet ?? (typeof CSSStyleSheet === 'function' ? CSSStyleSheet : null);
  if (!C || !Array.isArray(doc.adoptedStyleSheets)) return;
  try {
    const s = new C();
    s.replaceSync(SPACE_CSS);
    doc.adoptedStyleSheets = [...doc.adoptedStyleSheets, s];
    spaceStyled.add(doc);
  } catch { /* ignore */ }
}

const HEALTH_SUB: Readonly<Record<SpaceHealthState, string>> = {
  live: '',
  syncing: 'Syncing\u2026',
  offline: 'Offline \u2014 cached only',
  auth_expired: 'Session expired \u2014 sign in',
  revoked: 'Access revoked',
  schema_mismatch: 'Version mismatch',
};

export async function openSpaceFilterOverlay(opts: SpaceFilterOverlayOptions): Promise<SpaceFilterOverlayHandle> {
  const doc = opts.anchor.ownerDocument;
  const vw = opts.viewportWidth ?? doc.defaultView?.innerWidth ?? 1024;
  const isSheet = vw < 600;
  await Promise.all([
    import('@imp/components/icon'),
    import('@imp/components/popover'),
    ...(isSheet ? [import('@imp/components/sheet')] : []),
  ]);
  defineBadge();
  ensureSpaceOverlayCss(doc);

  const ac = new AbortController();
  const sig = ac.signal;
  opts.signal?.addEventListener('abort', () => close(), { once: true });

  let host: HTMLElement;
  let container: HTMLElement;
  if (isSheet) {
    const sheet = doc.createElement('imp-sheet') as HTMLElement & {
      side: string; title: string; detents: number[]; activeDetent: number; modal: boolean; dismissible: boolean;
      show?: () => void; hide?: () => void;
    };
    Object.assign(sheet, { side: 'bottom', title: 'Spaces', detents: [0.55], activeDetent: 0.55, modal: true, dismissible: true });
    host = sheet;
    container = sheet;
  } else {
    const pop = doc.createElement('imp-popover') as ImpPopover;
    Object.assign(pop, { trigger: 'manual' as const, placement: 'bottom-start' as const, anchor: opts.anchor });
    pop.setAttribute('role', 'dialog');
    pop.setAttribute('aria-label', 'Spaces');
    host = pop;
    container = pop;
  }
  host.dataset['part'] = 'space-filter-overlay';

  const list = doc.createElement('div');
  list.className = 'imp-wb-sp-list';
  list.setAttribute('role', 'listbox');
  list.setAttribute('aria-label', 'Filter by space');
  if (opts.isCoarseTouch) list.dataset['coarse'] = 'true';

  const mkIc = (name: string): HTMLElement => {
    const i = doc.createElement('imp-icon') as HTMLElement & { name: string; size: string };
    i.name = name; i.size = 'sm'; return i;
  };
  const focusables: HTMLElement[] = [];

  const addSpaceOption = (id: string, name: string, icon: string, active: boolean, health: SpaceHealthState = 'live', attention = 0): void => {
    const btn = doc.createElement('button');
    btn.type = 'button';
    btn.className = 'imp-wb-sp-row';
    btn.setAttribute('role', 'option');
    btn.setAttribute('aria-selected', String(active));
    btn.dataset['part'] = 'space-option';
    btn.dataset['spaceId'] = id;
    if (active) btn.dataset['active'] = 'true';
    const lead = mkIc(active ? 'check' : icon);
    const main = doc.createElement('span');
    main.className = 'imp-wb-sp-main';
    const nm = doc.createElement('span');
    nm.className = 'imp-wb-sp-name';
    nm.textContent = name;
    main.append(nm);
    const subTxt = HEALTH_SUB[health];
    if (subTxt) {
      const sub = doc.createElement('span');
      sub.className = 'imp-wb-sp-sub';
      sub.dataset['health'] = health;
      sub.textContent = subTxt;
      main.append(sub);
    }
    btn.append(lead, main);
    if (attention > 0) {
      const b = doc.createElement('imp-badge') as ImpBadge;
      b.size = 'sm'; b.tone = 'accent'; b.textContent = String(attention);
      btn.append(b);
    }
    if (health === 'offline' || health === 'auth_expired' || health === 'revoked' || health === 'schema_mismatch') {
      btn.append(mkIc(health === 'offline' ? 'wifi-off' : 'alert-triangle'));
    }
    btn.addEventListener('click', () => {
      close();
      opts.onSelectSpace(id);
    }, { signal: sig });
    list.append(btn);
    focusables.push(btn);
  };

  addSpaceOption('', 'All spaces', 'layers', opts.activeSpaceId === '');
  for (const sp of opts.spaces) {
    const att = (sp.waitingForMe || 0) + (sp.openApprovals || 0);
    addSpaceOption(sp.id, sp.displayName, sp.isShared ? 'users' : 'user', opts.activeSpaceId === sp.id, sp.health, att);
  }

  const validLinks = opts.linkedWorkbenches
    .map((l) => ({ ...l, safeUrl: sanitizeLinkedWorkbenchUrl(l.url) }))
    .filter((l) => l.safeUrl.length > 0);
  if (validLinks.length > 0) {
    const div = doc.createElement('div');
    div.className = 'imp-wb-sp-div';
    const hdr = doc.createElement('div');
    hdr.className = 'imp-wb-sp-hdr';
    hdr.textContent = 'Linked workbenches';
    list.append(div, hdr);
    for (const link of validLinks) {
      const a = doc.createElement('a');
      a.className = 'imp-wb-sp-link';
      a.href = link.safeUrl;
      a.target = '_blank';
      a.rel = 'noopener noreferrer';
      a.dataset['part'] = 'linked-workbench';
      a.dataset['linkId'] = link.id;
      const main = doc.createElement('span');
      main.className = 'imp-wb-sp-main';
      const nm = doc.createElement('span');
      nm.className = 'imp-wb-sp-name';
      nm.textContent = link.label;
      main.append(nm);
      a.append(mkIc('external-link'), main);
      if (link.unreadCount && link.unreadCount > 0) {
        const b = doc.createElement('imp-badge') as ImpBadge;
        b.size = 'sm'; b.tone = 'neutral'; b.textContent = String(link.unreadCount);
        a.append(b);
      }
      a.addEventListener('click', () => {
        opts.onOpenLinkedWorkbench?.(link);
        close();
      }, { signal: sig });
      list.append(a);
      focusables.push(a);
    }
  }

  if (opts.onManageSpaces) {
    const div2 = doc.createElement('div');
    div2.className = 'imp-wb-sp-div';
    const mgr = doc.createElement('button');
    mgr.type = 'button';
    mgr.className = 'imp-wb-sp-row';
    mgr.dataset['action'] = 'manage-spaces';
    mgr.append(mkIc('settings'), Object.assign(doc.createElement('span'), { className: 'imp-wb-sp-main', textContent: 'Manage spaces\u2026' }));
    mgr.addEventListener('click', () => {
      close();
      opts.onManageSpaces?.();
    }, { signal: sig });
    list.append(div2, mgr);
    focusables.push(mgr);
  }

  container.append(list);

  let closed = false;
  function close(restoreFocus = false): void {
    if (closed) return;
    closed = true;
    ac.abort();
    const h = host as HTMLElement & { hide?: () => void };
    if (typeof h.hide === 'function') h.hide();
    host.remove();
    if (restoreFocus && opts.anchor.isConnected) opts.anchor.focus({ preventScroll: true });
    opts.onClose?.();
  }

  list.addEventListener('keydown', (ev: KeyboardEvent) => {
    if (ev.key === 'Escape') {
      ev.preventDefault();
      ev.stopPropagation();
      close(true);
      return;
    }
    if (focusables.length === 0) return;
    const idx = focusables.indexOf(doc.activeElement as HTMLElement);
    if (ev.key === 'ArrowDown') {
      ev.preventDefault();
      focusables[(idx + 1) % focusables.length]!.focus();
    } else if (ev.key === 'ArrowUp') {
      ev.preventDefault();
      focusables[(idx - 1 + focusables.length) % focusables.length]!.focus();
    } else if (ev.key === 'Home') {
      ev.preventDefault();
      focusables[0]!.focus();
    } else if (ev.key === 'End') {
      ev.preventDefault();
      focusables[focusables.length - 1]!.focus();
    }
  }, { signal: sig });

  doc.addEventListener('pointerdown', (ev: Event) => {
    const t = ev.target as Node | null;
    if (t && (host.contains(t) || opts.anchor.contains(t))) return;
    close();
  }, { capture: true, signal: sig });

  host.addEventListener('imp-hide', () => close(), { once: true, signal: sig });
  host.addEventListener('imp-close', () => close(), { once: true, signal: sig });

  doc.body?.append(host);
  const h = host as HTMLElement & { show?: () => void };
  if (typeof h.show === 'function') h.show();
  const activeEl = focusables.find((f) => f.dataset['active'] === 'true') ?? focusables[0];
  activeEl?.focus?.({ preventScroll: true });

  return {
    element: host,
    close: () => close(true),
  };
}
