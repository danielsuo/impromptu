// Unit tests for shared desktop/mobile nav bar layout model, scoped persistence,
// mobile overflow math, OS edge guard, Go-palette entry, and Views pin helpers (task-385).
import assert from 'node:assert/strict';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/components', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const base = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (base) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${base}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

const [wb, shellMod, stateMod, memTrMod, idbMod, reactiveMod, focusMod, iconMod, viewsModel, viewsApi] = await Promise.all([
  import('../index.ts'),
  import('../shell.ts'),
  import('@imp/core/state'),
  import('@imp/core/transports/memory'),
  import('@imp/core/idb'),
  import('@imp/core/reactive'),
  import('@imp/core/focus'),
  import('@imp/components/icon'),
  import('../../../views/ui/views_model.ts'),
  import('../../../views/ui/views_api.ts'),
]);

const wbApi = wb as unknown as Record<string, unknown>;

interface NavLayout {
  readonly pinned: readonly string[];
  readonly unpinned: readonly string[];
}

interface NavItem {
  readonly id: string;
  readonly nav: 'primary' | 'actions' | 'none';
  readonly navOrder: number;
}

interface ResolvedNav<T extends NavItem = NavItem> {
  readonly pinned: readonly T[];
  readonly unpinned: readonly T[];
  readonly defaults: readonly T[];
  readonly customized: boolean;
  readonly canUnpin: boolean;
}

interface NavMutation {
  readonly layout: NavLayout | null;
  readonly changed: boolean;
  readonly reason?: 'unchanged' | 'last_pinned' | 'unknown';
}

function makeMemStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() { return map.size; },
    clear() { map.clear(); },
    getItem(k: string) { return map.get(k) ?? null; },
    key(i: number) { return [...map.keys()][i] ?? null; },
    removeItem(k: string) { map.delete(k); },
    setItem(k: string, v: string) { map.set(k, String(v)); },
  };
}

const mkPage = (id: string, nav: 'primary' | 'actions' | 'none', navOrder: number, plugin = 'ext') =>
  wb.normalizeWorkbenchPageInput({
    id,
    plugin,
    title: id[0]!.toUpperCase() + id.slice(1),
    icon: 'file',
    nav,
    navOrder,
    mode: 'module',
    layout: 'pane',
    widget: `${plugin}.${id}`,
  })!;

const BASE_PAGES = [
  mkPage('alpha', 'primary', 20, 'p_alpha'),
  mkPage('beta', 'primary', 30, 'p_beta'),
  mkPage('gamma', 'primary', 40, 'p_gamma'),
  mkPage('delta', 'primary', 50, 'p_delta'),
  wb.SETTINGS_PAGE_DESCRIPTOR,
  wb.DRAFTS_PAGE_DESCRIPTOR,
  mkPage('review', 'none', 60, 'p_review'),
  mkPage('v_ops', 'none', 80, 'p_custom'),
];

const ids = (list: readonly NavItem[]): string[] => list.map((x) => x.id);

describe('shared Workbench nav layout model, persistence & overflow (task-385)', () => {
  it('1. normalizes, resolves, pins, unpins, reorders, compacts, and guards >= 1 pinned + back exclusion', () => {
    const normalize = wbApi['normalizeWorkbenchNavLayout'] as (raw: unknown) => NavLayout | null;
    const same = wbApi['sameWorkbenchNavLayout'] as (a: NavLayout | null | undefined, b: NavLayout | null | undefined) => boolean;
    const resolveNav = wbApi['resolveWorkbenchNav'] as <T extends NavItem>(items: readonly T[], layout: NavLayout | null) => ResolvedNav<T>;
    const setPinned = wbApi['setWorkbenchNavPinned'] as (items: readonly NavItem[], layout: NavLayout | null, id: string, pinned: boolean) => NavMutation;
    const move = wbApi['moveWorkbenchNavItem'] as (items: readonly NavItem[], layout: NavLayout | null, id: string, toIndex: number) => NavMutation;
    const step = wbApi['stepWorkbenchNavItem'] as (items: readonly NavItem[], layout: NavLayout | null, id: string, delta: -1 | 1) => NavMutation;
    const reorder = wbApi['reorderWorkbenchNav'] as (items: readonly NavItem[], layout: NavLayout | null, order: readonly string[]) => NavMutation;
    const compact = wbApi['compactWorkbenchNavLayout'] as (items: readonly NavItem[], layout: NavLayout | null) => NavLayout | null;

    assert.equal(typeof normalize, 'function', 'normalizeWorkbenchNavLayout exported');
    assert.equal(typeof same, 'function', 'sameWorkbenchNavLayout exported');
    assert.equal(typeof resolveNav, 'function', 'resolveWorkbenchNav exported');
    assert.equal(typeof setPinned, 'function', 'setWorkbenchNavPinned exported');
    assert.equal(typeof move, 'function', 'moveWorkbenchNavItem exported');
    assert.equal(typeof step, 'function', 'stepWorkbenchNavItem exported');
    assert.equal(typeof reorder, 'function', 'reorderWorkbenchNav exported');
    assert.equal(typeof compact, 'function', 'compactWorkbenchNavLayout exported');

    // Fail-closed normalization strips 'back', reserved IDs, proto keys, invalid slugs, and duplicates.
    assert.equal(normalize(null), null);
    assert.equal(normalize('bad'), null);
    assert.equal(normalize({ pinned: [], unpinned: [] }), null);
    assert.equal(normalize({ pinned: ['back', 'feedback', '__proto__', 'BAD', ''], unpinned: ['back', 'constructor'] }), null);
    assert.deepEqual(
      normalize({ pinned: ['beta', 'alpha', 'beta', 'back', 'settings'], unpinned: ['gamma', 'alpha', 'gamma', 'prototype'] }),
      { pinned: ['beta', 'alpha', 'settings'], unpinned: ['gamma'] },
    );
    assert.equal(same(null, undefined), true);
    assert.equal(same({ pinned: ['alpha'], unpinned: [] }, { pinned: ['alpha'], unpinned: [] }), true);
    assert.equal(same({ pinned: ['alpha'], unpinned: [] }, { pinned: ['beta'], unpinned: [] }), false);

    // Default resolution follows primary -> actions by navOrder, omits nav='none' (incl. drafts) and any rogue 'back'.
    const withRogueBack: NavItem[] = [{ id: 'back', nav: 'primary', navOrder: 1 }, ...BASE_PAGES];
    const def = resolveNav(withRogueBack, null);
    assert.deepEqual(ids(def.pinned), ['alpha', 'beta', 'gamma', 'delta', 'settings']);
    assert.deepEqual(ids(def.unpinned), ['drafts', 'review', 'v_ops']);
    assert.equal(def.customized, false);
    assert.equal(def.canUnpin, true);

    // Stale saved unpins for nav='none' pages (drafts, review) prune/compact cleanly to null,
    // while explicit saved pinned arrays containing drafts stay honored (never silently stripped).
    assert.equal(compact(BASE_PAGES, { pinned: [], unpinned: ['drafts', 'review'] }), null);
    assert.deepEqual(
      ids(resolveNav(BASE_PAGES, { pinned: ['alpha', 'drafts', 'gamma', 'beta', 'delta', 'settings'], unpinned: [] }).pinned),
      ['alpha', 'drafts', 'gamma', 'beta', 'delta', 'settings'],
    );
    // Saved nav_layout without drafts omits drafts (nav='none').
    assert.deepEqual(
      ids(resolveNav(BASE_PAGES, { pinned: ['alpha', 'gamma', 'beta', 'delta', 'settings'], unpinned: [] }).pinned),
      ['alpha', 'gamma', 'beta', 'delta', 'settings'],
    );

    // Unpinning a default page records explicit unpin; re-pinning collapses back to null.
    const u1 = setPinned(BASE_PAGES, null, 'beta', false);
    assert.equal(u1.changed, true);
    assert.deepEqual(u1.layout, { pinned: [], unpinned: ['beta'] });
    assert.deepEqual(ids(resolveNav(BASE_PAGES, u1.layout).pinned), ['alpha', 'gamma', 'delta', 'settings']);
    const r1 = setPinned(BASE_PAGES, u1.layout, 'beta', true);
    assert.equal(r1.changed, true);
    assert.equal(r1.layout, null);
    // Pinning nav='none' drafts adds it before trailing actions; unpinning collapses back to null.
    const pd = setPinned(BASE_PAGES, null, 'drafts', true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, pd.layout).pinned), ['alpha', 'beta', 'gamma', 'delta', 'drafts', 'settings']);
    assert.equal(setPinned(BASE_PAGES, pd.layout, 'drafts', false).layout, null);

    // Pinning nav='none' (review & promoted v_ops) inserts before trailing actions (settings).
    const p1 = setPinned(BASE_PAGES, null, 'review', true);
    assert.equal(p1.changed, true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, p1.layout).pinned), ['alpha', 'beta', 'gamma', 'delta', 'review', 'settings']);
    const p2 = setPinned(BASE_PAGES, p1.layout, 'v_ops', true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, p2.layout).pinned), ['alpha', 'beta', 'gamma', 'delta', 'review', 'v_ops', 'settings']);

    // Promoted v_ops pinned then server page_nav flips to 'primary' -> compacts cleanly to null.
    const pv = setPinned(BASE_PAGES, null, 'v_ops', true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, pv.layout).pinned), ['alpha', 'beta', 'gamma', 'delta', 'v_ops', 'settings']);
    const promotedPrimary = BASE_PAGES.map((p) => (p.id === 'v_ops' ? mkPage('v_ops', 'primary', 80, 'p_custom') : p));
    assert.equal(compact(promotedPrimary, pv.layout), null);
    // Unpinning primary v_ops then server page_nav flips back to 'none' -> drops stale unpin.
    const uv = setPinned(promotedPrimary, null, 'v_ops', false);
    assert.deepEqual(uv.layout, { pinned: [], unpinned: ['v_ops'] });
    assert.equal(compact(BASE_PAGES, uv.layout), null);

    // Unpinning settings is allowed, but never-stranded invariant blocks emptying below 1 item.
    let cur: NavLayout | null = null;
    for (const id of ['settings', 'delta', 'gamma', 'beta']) {
      const res = setPinned(BASE_PAGES, cur, id, false);
      assert.equal(res.changed, true, `unpin ${id}`);
      cur = res.layout;
    }
    const onlyOne = resolveNav(BASE_PAGES, cur);
    assert.deepEqual(ids(onlyOne.pinned), ['alpha']);
    assert.equal(onlyOne.canUnpin, false);
    const blocked = setPinned(BASE_PAGES, cur, 'alpha', false);
    assert.equal(blocked.changed, false);
    assert.equal(blocked.reason, 'last_pinned');
    assert.equal(setPinned(BASE_PAGES, cur, 'back', true).reason, 'unknown');
    assert.equal(setPinned(BASE_PAGES, cur, 'missing', true).reason, 'unknown');

    // If the sole pinned plugin is later disabled, resolver falls back to first enabled default (settings).
    const settingsOnly = [wb.SETTINGS_PAGE_DESCRIPTOR, wb.DRAFTS_PAGE_DESCRIPTOR];
    assert.deepEqual(ids(resolveNav(settingsOnly, cur).pinned), ['settings']);
    assert.equal(resolveNav(settingsOnly, cur).canUnpin, false);

    // Move, step, and partial (mobile-visible subset) reorder preserve overflowed tail and collapse when restored.
    const m1 = move(BASE_PAGES, null, 'gamma', 0);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, m1.layout).pinned), ['gamma', 'alpha', 'beta', 'delta', 'settings']);
    const s1 = step(BASE_PAGES, m1.layout, 'gamma', 1);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, s1.layout).pinned), ['alpha', 'gamma', 'beta', 'delta', 'settings']);
    const s2 = step(BASE_PAGES, s1.layout, 'gamma', 1);
    assert.equal(s2.layout, null, 'stepping back to default collapses to null');
    assert.equal(step(BASE_PAGES, null, 'alpha', -1).changed, false);
    const sub = reorder(BASE_PAGES, null, ['beta', 'alpha', 'gamma']);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, sub.layout).pinned), ['beta', 'alpha', 'gamma', 'delta', 'settings']);

    // Newly installed nav='primary' plugin inserts at its default slot without clobbering custom order.
    const withNewMid = [...BASE_PAGES, mkPage('fresh', 'primary', 35, 'p_fresh')];
    assert.deepEqual(
      ids(resolveNav(withNewMid, m1.layout).pinned),
      ['gamma', 'alpha', 'beta', 'fresh', 'delta', 'settings'],
    );
    const withNewTail = [...BASE_PAGES, mkPage('omega', 'primary', 70, 'p_omega')];
    assert.deepEqual(
      ids(resolveNav(withNewTail, m1.layout).pinned),
      ['gamma', 'alpha', 'beta', 'delta', 'omega', 'settings'],
    );

    // Disabled plugin is omitted cleanly and retains its saved position across edits + re-enable.
    const custom = move(BASE_PAGES, null, 'delta', 0).layout;
    const withoutDelta = BASE_PAGES.filter((p) => p.id !== 'delta');
    assert.deepEqual(ids(resolveNav(withoutDelta, custom).pinned), ['alpha', 'beta', 'gamma', 'settings']);
    const editedWhileOff = step(withoutDelta, custom, 'gamma', -1).layout;
    assert.deepEqual(ids(resolveNav(BASE_PAGES, editedWhileOff).pinned), ['delta', 'alpha', 'gamma', 'beta', 'settings']);
  });

  it('2. computes mobile overflow capacity (320/375/443), <= 20px OS edge guard, glyphs & > Customize navigation', () => {
    const cap = wbApi['resolveMobileNavCapacity'] as (availPx: number, minSlotPx?: number) => number;
    const split = wbApi['splitMobileNavItems'] as <T>(items: readonly T[], capacity: number, reserveTrailing: boolean) => {
      readonly visible: readonly T[];
      readonly overflow: readonly T[];
    };
    const inEdge = wbApi['isInNavOsEdge'] as (clientX: number, vw: number) => boolean;
    assert.equal(typeof cap, 'function');
    assert.equal(typeof split, 'function');
    assert.equal(typeof inEdge, 'function');

    // 320 - 16 = 304 -> 6 total (5 views + More); 375 - 16 = 359 -> 8 (7 + Customize/More); 443 - 16 = 427 -> 8.
    assert.equal(cap(304), 6);
    assert.equal(cap(359), 8);
    assert.equal(cap(427), 8);
    assert.equal(cap(0), 2);

    const seven = ['a', 'b', 'c', 'd', 'e', 'f', 'g'];
    assert.deepEqual(split(seven, 6, true), { visible: ['a', 'b', 'c', 'd', 'e'], overflow: ['f', 'g'] });
    assert.deepEqual(split(seven, 8, true), { visible: seven, overflow: [] });
    assert.deepEqual(split([...seven, 'h', 'i'], 8, true), { visible: seven, overflow: ['h', 'i'] });
    assert.deepEqual(split(seven, 7, false), { visible: seven, overflow: [] });
    assert.deepEqual(split(seven, 6, false), { visible: ['a', 'b', 'c', 'd', 'e'], overflow: ['f', 'g'] });

    // Strict <= 20px OS edge guard on both horizontal edges.
    for (const x of [0, 10, 16, 19, 20, 355, 356, 360, 375]) {
      assert.equal(inEdge(x, 375), true, `x=${x} must be inside 20px OS edge guard`);
    }
    for (const x of [21, 100, 354]) {
      assert.equal(inEdge(x, 375), false, `x=${x} must be outside 20px OS edge guard`);
    }

    // Shared pin / pin-off / sliders glyphs registered in @imp/components/icon.
    for (const name of ['pin', 'pin-off', 'sliders']) {
      assert.equal(iconMod.hasIcon(name), true, `missing icon ${name}`);
      assert.equal(iconMod.RTL_FLIP_ICONS.has(name as never), false);
    }

    // > Go palette includes Customize navigation (below Views, never # or go:settings:).
    const goItems = shellMod.buildWorkbenchGoItems({
      activeView: 'alpha',
      query: 'customize',
      layouts: [{ id: 'layout:p_alpha:alpha', label: 'Alpha', commandId: 'workbench.view.alpha' }],
      disabledPlugins: [],
      sections: [],
    });
    const cust = goItems.find((i) => i.commandId === 'workbench.nav.customize');
    assert.ok(cust, 'expected Customize navigation in > Go items');
    assert.equal(cust.label, 'Customize navigation');
    assert.equal(cust.category, 'Layouts');
    assert.ok((cust.scoreBoost ?? 999) < 200);
  });

  it('3. scopes nav layout per (instanceId, principalHash, storeId), syncs tabs, and wipes <= 100 ms on purge', async () => {
    const createStore = wbApi['createWorkbenchNavLayoutStore'] as (opts: Record<string, unknown>) => {
      readonly hintKey: string;
      readonly layout: { peek(): NavLayout | null };
      hydrate(): void;
      set(next: NavLayout | null): boolean;
      applyExternalHint(raw: string | null): void;
      clear(opts?: { readonly persist?: boolean }): void;
      dispose(): void;
    };
    assert.equal(typeof createStore, 'function');
    assert.equal(wbApi['WORKBENCH_NAV_LAYOUT_KEY'], 'workbench.nav.layout.v1');

    const localBacking = makeMemStorage();
    const bootBacking = makeMemStorage();
    const transport = memTrMod.createMemoryTransport({ storeId: 'default', storeUid: 'uid-1' });
    const mkState = () => stateMod.createState({
      storeId: 'default',
      transport,
      storage: wb.createWorkbenchLocalStateStorage(localBacking),
      channelFactory: null,
      url: null,
    });

    const st1 = mkState();
    const a = createStore({ state: st1, instanceId: 'inst_a', principalHash: 'p1', storeId: 's1', bootStorage: bootBacking });
    const bPrincipal = createStore({ state: st1, instanceId: 'inst_a', principalHash: 'p2', storeId: 's1', bootStorage: bootBacking });
    const bStore = createStore({ state: st1, instanceId: 'inst_a', principalHash: 'p1', storeId: 's2', bootStorage: bootBacking });
    const bInst = createStore({ state: st1, instanceId: 'inst_b', principalHash: 'p1', storeId: 's1', bootStorage: bootBacking });
    await st1.ready;
    for (const s of [a, bPrincipal, bStore, bInst]) s.hydrate();

    assert.equal(a.set({ pinned: ['gamma', 'alpha', 'back'], unpinned: ['beta'] }), true);
    assert.equal(bInst.set({ pinned: ['delta', 'alpha'], unpinned: [] }), true);
    assert.deepEqual(a.layout.peek(), { pinned: ['gamma', 'alpha'], unpinned: ['beta'] });
    assert.equal(bPrincipal.layout.peek(), null, 'isolated by principalHash');
    assert.equal(bStore.layout.peek(), null, 'isolated by storeId');
    assert.deepEqual(bInst.layout.peek(), { pinned: ['delta', 'alpha'], unpinned: [] });

    // Frame-0 boot hint paints before state.ready (zero cold-boot flash).
    const st2 = mkState();
    const aReload = createStore({ state: st2, instanceId: 'inst_a', principalHash: 'p1', storeId: 's1', bootStorage: bootBacking });
    assert.deepEqual(aReload.layout.peek(), { pinned: ['gamma', 'alpha'], unpinned: ['beta'] });
    await st2.ready;
    aReload.hydrate();
    assert.deepEqual(aReload.layout.peek(), { pinned: ['gamma', 'alpha'], unpinned: ['beta'] });

    // Same-scope external storage-event hint syncs live without touching sibling scopes.
    aReload.applyExternalHint(JSON.stringify({ pinned: ['beta', 'alpha'], unpinned: ['settings'] }));
    assert.deepEqual(aReload.layout.peek(), { pinned: ['beta', 'alpha'], unpinned: ['settings'] });
    aReload.applyExternalHint('not-json');
    assert.equal(aReload.layout.peek(), null);
    aReload.applyExternalHint(JSON.stringify({ pinned: ['gamma', 'alpha'], unpinned: ['beta'] }));
    aReload.applyExternalHint(null);
    assert.equal(aReload.layout.peek(), null);

    // purgeInstance wipes inst_a boot hint in <= 100 ms while preserving inst_b.
    const t0 = performance.now();
    a.clear({ persist: false });
    await idbMod.purgeInstance('inst_a', { localStorage: bootBacking, sessionStorage: null, indexedDB: null });
    assert.ok(performance.now() - t0 <= 100);
    assert.equal(a.layout.peek(), null);
    assert.equal(bootBacking.getItem(a.hintKey), null);
    assert.ok(bootBacking.getItem(bInst.hintKey), 'sibling instance preserved');

    for (const s of [a, bPrincipal, bStore, bInst, aReload]) s.dispose();
    st1.dispose();
    st2.dispose();
  });

  it('4. mounts bottombar with mobile More overflow, active/badge rollup, Alt+Arrow reorder & Views syncNav', async () => {
    const { signal } = reactiveMod;
    type Listener = (ev: Record<string, unknown>) => void;
    const g = globalThis as Record<string, unknown>;
    const prevHtmlEl = g['HTMLElement'];
    const prevHtmlBtn = g['HTMLButtonElement'];
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly listeners = new Map<string, Set<Listener>>();
      children: FakeEl[] = [];
      parentNode: FakeEl | null = null;
      id = '';
      type = '';
      className = '';
      name = '';
      size = '';
      variant = '';
      tone = '';
      textContent = '';
      hidden = false;
      disabled = false;
      inert = false;
      _tabIndex = 0;
      get tabIndex(): number { return this._tabIndex; }
      set tabIndex(v: number) { this._tabIndex = v; this.attrs.set('tabindex', String(v)); }
      get isConnected(): boolean { return this.parentNode !== null; }
      get firstChild(): FakeEl | null { return this.children[0] ?? null; }
      get nextSibling(): FakeEl | null {
        if (!this.parentNode) return null;
        const i = this.parentNode.children.indexOf(this);
        return i >= 0 ? (this.parentNode.children[i + 1] ?? null) : null;
      }
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      contains(other: unknown): boolean { return other === this || this.children.some((c) => c.contains(other)); }
      focus(): void { this.ownerDocument.activeElement = this; }
      append(...nodes: FakeEl[]): void {
        for (const n of nodes) { if (n.parentNode) n.remove(); n.parentNode = this; this.children.push(n); }
      }
      insertBefore(node: FakeEl, ref: FakeEl | null): FakeEl {
        if (node.parentNode) node.remove();
        node.parentNode = this;
        const idx = ref ? this.children.indexOf(ref) : -1;
        if (idx >= 0) this.children.splice(idx, 0, node);
        else this.children.push(node);
        return node;
      }
      replaceChildren(...nodes: FakeEl[]): void {
        for (const c of this.children) c.parentNode = null;
        this.children = [];
        this.append(...nodes);
      }
      remove(): void {
        if (!this.parentNode) return;
        this.parentNode.children = this.parentNode.children.filter((c) => c !== this);
        this.parentNode = null;
      }
      addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let set = this.listeners.get(type);
        if (!set) { set = new Set(); this.listeners.set(type, set); }
        set.add(fn);
        opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
      }
      emit(type: string, ev: Record<string, unknown>): void {
        for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
      }
    }
    class FakeDoc {
      readonly documentElement = { dir: 'ltr' };
      readonly defaultView = {
        innerWidth: 320,
        listeners: new Map<string, Set<Listener>>(),
        addEventListener(type: string, fn: Listener): void {
          let set = this.listeners.get(type);
          if (!set) { set = new Set(); this.listeners.set(type, set); }
          set.add(fn);
        },
      };
      activeElement: FakeEl | null = null;
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
    }
    g['HTMLElement'] = FakeEl;
    g['HTMLButtonElement'] = FakeEl;
    try {
      const doc = new FakeDoc();
      const root = doc.createElement('div');
      const rail = doc.createElement('div');
      const layout = signal<NavLayout | null>(null);
      const sevenPages = [
        mkPage('p1', 'primary', 10),
        mkPage('p2', 'primary', 20),
        mkPage('p3', 'primary', 30),
        mkPage('p4', 'primary', 40),
        mkPage('p5', 'primary', 50),
        mkPage('p6', 'primary', 60),
        wb.SETTINGS_PAGE_DESCRIPTOR,
      ];
      const view = signal('p6');
      const unread = signal(new Map([['p6', { count: 4, mentions: 1 }]]));
      const steps: Array<[string, -1 | 1]> = [];
      const ac = new AbortController();
      const mounted = wb.mountWorkbenchBottombar(root as unknown as HTMLElement, {
        view,
        pages: signal(sevenPages),
        pageUnread: unread,
        pendingRestartCount: signal(0),
        keyboardOpen: signal(false),
        railRoot: rail as unknown as HTMLElement,
        navigateView: () => {},
        dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as never,
        signal: ac.signal,
        navLayout: {
          layout,
          onSetPinned: () => true,
          onStep: (id: string, delta: -1 | 1) => { steps.push([id, delta]); return true; },
          onReorder: () => true,
          onReset: () => true,
        },
      } as never);
      const nav = mounted.navElement as unknown as FakeEl;
      const slotIds = () => nav.children.filter((c) => c.dataset['slotId']).map((c) => c.dataset['slotId']);
      assert.deepEqual(slotIds(), ['p1', 'p2', 'p3', 'p4', 'p5'], '320px shows 5 views + More');
      const custBtn = nav.children.find((c) => c.dataset['part'] === 'nav-customize');
      assert.ok(custBtn, 'trailing customize/more button mounted');
      assert.equal(custBtn.dataset['slotId'], undefined, 'no data-slot-id on customize/more');
      assert.equal(custBtn.dataset['overflow'], 'true');
      assert.equal(custBtn.dataset['overflowCount'], '2');
      assert.equal(custBtn.dataset['active'], 'true', 'More highlights when overflowed p6 is active');
      const moreBadge = custBtn.children[0]?.children.find((c) => c.dataset['part'] === 'count');
      const moreSec = custBtn.children[0]?.children.find((c) => c.dataset['part'] === 'secondary-count');
      assert.equal(moreBadge?.hidden, false);
      assert.equal(moreBadge?.textContent, '1');
      assert.equal(moreBadge?.dataset['kind'], 'attention');
      assert.equal(moreBadge?.tone, 'warn');
      assert.equal(moreBadge?.variant, 'solid');
      assert.equal(moreSec?.hidden, true);
      assert.equal(custBtn.children[0]?.dataset['dualBadge'], undefined);
      assert.equal(custBtn.getAttribute('aria-label'), 'More views (2, active) \u00b7 1 unread mention, 3 other unread messages');

      // Overflowed view with mentions + waiting merges into one combined attention badge on More trigger (task-806).
      unread.value = new Map([['p6', { count: 4, mentions: 1, waiting: 3 }]]);
      assert.equal(moreBadge?.hidden, false);
      assert.equal(moreBadge?.textContent, '4');
      assert.equal(moreBadge?.dataset['kind'], 'attention');
      assert.equal(moreBadge?.tone, 'warn');
      assert.equal(moreBadge?.variant, 'solid');
      assert.equal(moreSec?.hidden, true);
      assert.equal(custBtn.children[0]?.dataset['dualBadge'], undefined);
      assert.equal(custBtn.getAttribute('aria-label'), 'More views (2, active) \u00b7 1 unread mention, 3 waiting on you, 3 other unread messages');
      unread.value = new Map([['p6', { count: 0, mentions: 0, waiting: 2 }]]);
      assert.equal(moreBadge?.hidden, false);
      assert.equal(moreBadge?.textContent, '2');
      assert.equal(moreBadge?.dataset['kind'], 'attention');
      assert.equal(moreBadge?.tone, 'warn');
      assert.equal(moreBadge?.variant, 'solid');
      assert.equal(moreSec?.hidden, true);
      assert.equal(custBtn.children[0]?.dataset['dualBadge'], undefined);
      assert.equal(custBtn.getAttribute('aria-label'), 'More views (2, active) \u00b7 2 waiting on you');

      // Multi-view overflow sum-before-cap and waiting-only alongside an overflowed indicator view.
      const multiPages = [...sevenPages.slice(0, 6), mkPage('p7', 'primary', 70), wb.SETTINGS_PAGE_DESCRIPTOR];
      const multiInd = signal<wb.ChromeIndicator | null>(null);
      const multiUnread = signal<ReadonlyMap<string, { count: number; mentions?: number; waiting?: number }>>(new Map([
        ['p6', { count: 60, mentions: 60, waiting: 0 }],
        ['p7', { count: 50, mentions: 0, waiting: 50 }],
      ]));
      const multiAc = new AbortController();
      const multiMounted = wb.mountWorkbenchBottombar(doc.createElement('div') as unknown as HTMLElement, {
        view: signal('p1'),
        pages: signal(multiPages),
        pageUnread: multiUnread,
        pageHooks: signal(new Map([['p7', { id: 'p7', indicator: multiInd }]])),
        pendingRestartCount: signal(0),
        keyboardOpen: signal(false),
        railRoot: doc.createElement('div') as unknown as HTMLElement,
        navigateView: () => {},
        dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as never,
        signal: multiAc.signal,
        navLayout: {
          layout: signal({ pinned: ['p1', 'p2', 'p3', 'p4', 'p5', 'p6', 'p7', 'settings'], unpinned: [] }),
          onSetPinned: () => true,
          onStep: () => true,
          onReorder: () => true,
          onReset: () => true,
        },
      } as never);
      const multiMore = (multiMounted.navElement as unknown as FakeEl).children.find((c) => c.dataset['part'] === 'nav-customize')!;
      const multiBadge = multiMore.children[0]?.children.find((c) => c.dataset['part'] === 'count')!;
      const multiSec = multiMore.children[0]?.children.find((c) => c.dataset['part'] === 'secondary-count')!;
      assert.equal(multiBadge.textContent, '99+');
      assert.equal(multiBadge.dataset['kind'], 'attention');
      assert.equal(multiBadge.tone, 'warn');
      assert.equal(multiBadge.variant, 'solid');
      assert.equal(multiSec.hidden, true);
      assert.equal(multiMore.children[0]?.dataset['dualBadge'], undefined);
      // Waiting-only alongside an overflowed indicator view stays symmetric with mention-only.
      multiInd.value = { tone: 'danger', count: 3, tooltip: 'p7 · 3 blocked', ariaLabel: 'p7 · 3 blocked' };
      multiUnread.value = new Map([['p6', { count: 0, mentions: 0, waiting: 2 }]]);
      assert.equal(multiBadge.textContent, '2');
      assert.equal(multiBadge.dataset['kind'], 'attention');
      assert.equal(multiBadge.tone, 'warn');
      assert.equal(multiBadge.variant, 'solid');
      assert.equal(multiSec.hidden, true);
      assert.equal(multiMore.children[0]?.dataset['dualBadge'], undefined);
      // Indicator-only overflow preserves totalCount + badgeTone + N item(s).
      multiUnread.value = new Map();
      assert.equal(multiBadge.textContent, '3');
      assert.equal(multiBadge.tone, 'danger');
      assert.equal(multiBadge.variant, 'solid');
      assert.equal(multiBadge.dataset['kind'], undefined);
      assert.equal(multiSec.hidden, true);
      assert.match(multiMore.getAttribute('aria-label') ?? '', /\u00b7 3 items$/);
      multiAc.abort();
      unread.value = new Map([['p6', { count: 4, mentions: 1 }]]);

      // Resize to 375px: all 7 default views fit + Customize button (0 overflow).
      doc.defaultView.innerWidth = 375;
      for (const fn of doc.defaultView.listeners.get('resize') ?? []) fn({});
      assert.deepEqual(slotIds(), ['p1', 'p2', 'p3', 'p4', 'p5', 'p6', 'settings']);
      assert.equal(custBtn.dataset['overflow'], 'false');
      assert.equal(custBtn.dataset['overflowCount'], '0');
      assert.equal(custBtn.dataset['active'], 'false');
      assert.equal(moreBadge?.hidden, true);

      // RTL-aware Alt+Arrow keyboard reorder on horizontal nav.
      const p2Btn = nav.children.find((c) => c.dataset['slotId'] === 'p2')!;
      p2Btn.focus();
      nav.emit('keydown', { key: 'ArrowRight', altKey: true, target: p2Btn, preventDefault() {}, stopPropagation() {} });
      doc.documentElement.dir = 'rtl';
      nav.emit('keydown', { key: 'ArrowRight', altKey: true, target: p2Btn, preventDefault() {}, stopPropagation() {} });
      assert.deepEqual(steps, [['p2', 1], ['p2', -1]]);
      ac.abort();
    } finally {
      if (prevHtmlEl === undefined) delete g['HTMLElement']; else g['HTMLElement'] = prevHtmlEl;
      if (prevHtmlBtn === undefined) delete g['HTMLButtonElement']; else g['HTMLButtonElement'] = prevHtmlBtn;
    }

    // Views model nav-pin override label + syncNav promoted page_nav helper.
    const vm = viewsModel as unknown as Record<string, unknown>;
    const va = viewsApi as unknown as Record<string, unknown>;
    assert.equal(typeof vm['describeNavPinOverride'], 'function');
    assert.equal(typeof va['syncNav'], 'function');
    const descOv = vm['describeNavPinOverride'] as (nav: 'primary' | 'actions' | 'none' | undefined, pinned: boolean | undefined) => string | null;
    assert.equal(descOv('primary', true), null);
    assert.equal(descOv('actions', true), null);
    assert.equal(descOv('none', false), null);
    assert.equal(descOv('primary', false), 'Unpinned');
    assert.equal(descOv('actions', false), 'Unpinned');
    assert.equal(descOv('none', true), 'Pinned');

    // syncNav skips non-promoted slugs, moves promoted v_<slug> page_nav + refreshes, and fails closed offline.
    const syncNav = va['syncNav'] as (host: Record<string, unknown>, id: string, pinned: boolean, sig: AbortSignal) => Promise<boolean>;
    const calls: Array<{ url: string; body?: unknown }> = [];
    let refreshed = 0;
    const fakeClient = {
      baseUrl: '',
      resolveUrl: (u: string) => u,
      fetch: async () => { throw new Error('unexpected fetch'); },
      json: async (u: string, init?: { body?: string }) => {
        calls.push({ url: u, ...(init?.body ? { body: JSON.parse(init.body) } : {}) });
        if (u.startsWith('/api/views/instances?')) {
          return { instances: [{ node_version: 3, owner: 'human:tester', instance: { id: 'vi_1', lifecycle: 'active', surface: 'page', placement: { page_slug: 'v_ops', page_nav: 'none', order: 1 } } }] };
        }
        return { record: { node_version: 4, owner: 'human:tester', instance: { id: 'vi_1', lifecycle: 'active', surface: 'page', placement: { page_slug: 'v_ops', page_nav: 'primary', order: 1 } } } };
      },
    };
    const fakeHost = {
      client: fakeClient,
      state: { sync: { peek: () => ({ phase: 'live', storeId: 'default' }) } },
      refreshPages: async () => { refreshed += 1; },
    };
    const sAc = new AbortController();
    assert.equal(await syncNav(fakeHost, 'settings', false, sAc.signal), false);
    assert.equal(calls.length, 0);
    assert.equal(await syncNav(fakeHost, 'v_ops', true, sAc.signal), true);
    assert.equal(refreshed, 1);
    assert.equal(calls[1]?.url, '/api/views/instances/vi_1/move');
    assert.equal((calls[1]?.body as Record<string, unknown>)['page_nav'], 'primary');
    assert.equal((calls[1]?.body as Record<string, unknown>)['expected_version'], 3);
    await assert.rejects(
      () => syncNav({ ...fakeHost, state: { sync: { peek: () => ({ phase: 'offline', storeId: 'default' }) } } }, 'v_ops', false, sAc.signal),
      /offline/i,
    );
  });

  it('5. setWorkbenchNavPinned inserts/reorders at exact index & resolveNavDropSlot matches LTR/RTL/in-bar/external (task-411)', () => {
    const resolveNav = wbApi['resolveWorkbenchNav'] as <T extends NavItem>(items: readonly T[], layout: NavLayout | null) => ResolvedNav<T>;
    const setPinned = wbApi['setWorkbenchNavPinned'] as (
      items: readonly NavItem[], layout: NavLayout | null, id: string, pinned: boolean, index?: number,
    ) => NavMutation;
    const resolveSlot = wbApi['resolveNavDropSlot'] as (
      boxes: readonly { readonly start: number; readonly end: number; readonly center: number }[],
      coord: number,
      rtl: boolean,
      fromIdx?: number,
    ) => { readonly slot: number; readonly index: number };

    assert.equal(typeof resolveSlot, 'function', 'resolveNavDropSlot exported');

    // Default pinned: alpha(0), beta(1), gamma(2), delta(3), settings(4) (drafts is nav='none').
    const base = ids(resolveNav(BASE_PAGES, null).pinned);
    assert.deepEqual(base, ['alpha', 'beta', 'gamma', 'delta', 'settings']);

    // Pin unpinned at index 0, middle, end, and clamped out-of-bounds.
    const at0 = setPinned(BASE_PAGES, null, 'review', true, 0);
    assert.equal(at0.changed, true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, at0.layout).pinned), ['review', 'alpha', 'beta', 'gamma', 'delta', 'settings']);

    const at2 = setPinned(BASE_PAGES, null, 'review', true, 2);
    assert.equal(at2.changed, true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, at2.layout).pinned), ['alpha', 'beta', 'review', 'gamma', 'delta', 'settings']);

    const atEnd = setPinned(BASE_PAGES, null, 'review', true, 99);
    assert.equal(atEnd.changed, true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, atEnd.layout).pinned), ['alpha', 'beta', 'gamma', 'delta', 'settings', 'review']);

    const atNeg = setPinned(BASE_PAGES, null, 'review', true, -5);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, atNeg.layout).pinned), ['review', 'alpha', 'beta', 'gamma', 'delta', 'settings']);

    // Re-pin an explicitly unpinned default page at a chosen slot (not its default slot).
    const unp = setPinned(BASE_PAGES, null, 'gamma', false);
    const repin = setPinned(BASE_PAGES, unp.layout, 'gamma', true, 1);
    assert.equal(repin.changed, true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, repin.layout).pinned), ['alpha', 'gamma', 'beta', 'delta', 'settings']);

    // Reorder an already-pinned page to exact resulting index with zero duplicates; same index is unchanged.
    const mvFwd = setPinned(BASE_PAGES, null, 'alpha', true, 2);
    assert.equal(mvFwd.changed, true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, mvFwd.layout).pinned), ['beta', 'gamma', 'alpha', 'delta', 'settings']);

    const mvBack = setPinned(BASE_PAGES, null, 'settings', true, 1);
    assert.equal(mvBack.changed, true);
    assert.deepEqual(ids(resolveNav(BASE_PAGES, mvBack.layout).pinned), ['alpha', 'settings', 'beta', 'gamma', 'delta']);

    const mvSame = setPinned(BASE_PAGES, null, 'beta', true, 1);
    assert.equal(mvSame.changed, false);
    assert.equal(mvSame.reason, 'unchanged');

    // Non-finite index falls back to default pin behavior (unchanged if already pinned).
    const mvNan = setPinned(BASE_PAGES, null, 'beta', true, Number.NaN);
    assert.equal(mvNan.changed, false);

    // Unknown ID rejected cleanly.
    const unk = setPinned(BASE_PAGES, null, 'missing', true, 0);
    assert.deepEqual({ changed: unk.changed, reason: unk.reason }, { changed: false, reason: 'unknown' });

    // Shared slot resolver: LTR / vertical ascending boxes.
    const ltr = [
      { start: 0, end: 40, center: 20 },
      { start: 40, end: 80, center: 60 },
      { start: 80, end: 120, center: 100 },
    ];
    assert.deepEqual(resolveSlot([], 10, false), { slot: 0, index: 0 });
    assert.deepEqual(resolveSlot(ltr, 5, false), { slot: 0, index: 0 });
    assert.deepEqual(resolveSlot(ltr, 19, false), { slot: 0, index: 0 });
    assert.deepEqual(resolveSlot(ltr, 40, false), { slot: 1, index: 1 });
    assert.deepEqual(resolveSlot(ltr, 80, false), { slot: 2, index: 2 });
    assert.deepEqual(resolveSlot(ltr, 110, false), { slot: 3, index: 3 });

    // Already-pinned / in-bar adjustment (fromIdx = 0 and fromIdx = 2).
    assert.deepEqual(resolveSlot(ltr, 20, false, 0), { slot: 1, index: 0 });
    assert.deepEqual(resolveSlot(ltr, 59, false, 0), { slot: 1, index: 0 });
    assert.deepEqual(resolveSlot(ltr, 60, false, 0), { slot: 2, index: 1 });
    assert.deepEqual(resolveSlot(ltr, 100, false, 0), { slot: 3, index: 2 });
    assert.deepEqual(resolveSlot(ltr, 100, false, 2), { slot: 3, index: 2 });
    assert.deepEqual(resolveSlot(ltr, 60, false, 2), { slot: 1, index: 1 });
    assert.deepEqual(resolveSlot(ltr, 20, false, 2), { slot: 0, index: 0 });

    // RTL horizontal descending boxes.
    const rtl = [
      { start: 80, end: 120, center: 100 },
      { start: 40, end: 80, center: 60 },
      { start: 0, end: 40, center: 20 },
    ];
    assert.deepEqual(resolveSlot(rtl, 115, true), { slot: 0, index: 0 });
    assert.deepEqual(resolveSlot(rtl, 80, true), { slot: 1, index: 1 });
    assert.deepEqual(resolveSlot(rtl, 40, true), { slot: 2, index: 2 });
    assert.deepEqual(resolveSlot(rtl, 10, true), { slot: 3, index: 3 });
    assert.deepEqual(resolveSlot(rtl, 60, true, 0), { slot: 2, index: 1 });
    assert.deepEqual(resolveSlot(rtl, 60, true, 2), { slot: 1, index: 1 });
  });

  it('6. opens pinned & unpinned views directly from Customize and More without pinning (task-fw-0cb71cb5f26550bf)', async () => {
    await Promise.all([import('@imp/components/row'), import('@imp/components/sheet')]);
    const { signal } = reactiveMod;
    const setPinned = wbApi['setWorkbenchNavPinned'] as (items: readonly NavItem[], layout: NavLayout | null, id: string, pinned: boolean) => NavMutation;
    const step = wbApi['stepWorkbenchNavItem'] as (items: readonly NavItem[], layout: NavLayout | null, id: string, delta: -1 | 1) => NavMutation;
    type Listener = (ev: Record<string, unknown>) => void;
    const g = globalThis as Record<string, unknown>;
    const prevHtmlEl = g['HTMLElement'];
    const prevHtmlBtn = g['HTMLButtonElement'];
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly listeners = new Map<string, Set<Listener>>();
      children: FakeEl[] = [];
      parentNode: FakeEl | null = null;
      id = '';
      type = '';
      className = '';
      name = '';
      size = '';
      variant = '';
      tone = '';
      title = '';
      textContent = '';
      hidden = false;
      disabled = false;
      inert = false;
      readonly style: Record<string, string> = {};
      interactive = false;
      selected = false;
      open = false;
      _tabIndex = 0;
      get tabIndex(): number { return this._tabIndex; }
      set tabIndex(v: number) { this._tabIndex = v; this.attrs.set('tabindex', String(v)); }
      get isConnected(): boolean { return this.parentNode !== null; }
      get firstChild(): FakeEl | null { return this.children[0] ?? null; }
      get nextSibling(): FakeEl | null {
        if (!this.parentNode) return null;
        const i = this.parentNode.children.indexOf(this);
        return i >= 0 ? (this.parentNode.children[i + 1] ?? null) : null;
      }
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      contains(other: unknown): boolean { return other === this || this.children.some((c) => c.contains(other)); }
      focus(): void { this.ownerDocument.activeElement = this; }
      show(): void { this.open = true; }
      hide(): void { this.open = false; }
      close(): void { this.open = false; }
      updatePosition(): void {}
      append(...nodes: FakeEl[]): void {
        for (const n of nodes) { if (n.parentNode) n.remove(); n.parentNode = this; this.children.push(n); }
      }
      appendChild(node: FakeEl): FakeEl { this.append(node); return node; }
      insertBefore(node: FakeEl, ref: FakeEl | null): FakeEl {
        if (node.parentNode) node.remove();
        node.parentNode = this;
        const idx = ref ? this.children.indexOf(ref) : -1;
        if (idx >= 0) this.children.splice(idx, 0, node);
        else this.children.push(node);
        return node;
      }
      replaceChildren(...nodes: FakeEl[]): void {
        for (const c of this.children) c.parentNode = null;
        this.children = [];
        this.append(...nodes);
      }
      remove(): void {
        if (!this.parentNode) return;
        this.parentNode.children = this.parentNode.children.filter((c) => c !== this);
        this.parentNode = null;
      }
      closest(sel: string): FakeEl | null {
        if (sel === '[data-page-id]') {
          for (let cur: FakeEl | null = this; cur; cur = cur.parentNode) {
            if (cur.dataset['pageId'] !== undefined) return cur;
          }
        } else if (sel === '[data-imp-preserve-overlays]') {
          for (let cur: FakeEl | null = this; cur; cur = cur.parentNode) {
            if (cur.attrs.has('data-imp-preserve-overlays')) return cur;
          }
        }
        return null;
      }
      findAll(pred: (el: FakeEl) => boolean, out: FakeEl[] = []): FakeEl[] {
        for (const c of this.children) {
          if (pred(c)) out.push(c);
          c.findAll(pred, out);
        }
        return out;
      }
      find(pred: (el: FakeEl) => boolean): FakeEl | null {
        return this.findAll(pred)[0] ?? null;
      }
      querySelector(sel: string): FakeEl | null {
        const pid = /^\[data-page-id="([^"]+)"\]$/.exec(sel);
        if (pid) return this.find((e) => e.dataset['pageId'] === pid[1]);
        const act = /^(button)?\[data-action="([^"]+)"\](?::not\((?::disabled|\[disabled\])\))?$/.exec(sel);
        if (act) {
          const needEnabled = sel.includes(':not(');
          return this.find((e) => (!act[1] || e.tagName === 'BUTTON') && e.dataset['action'] === act[2] && (!needEnabled || !e.disabled));
        }
        if (sel === 'button:not([disabled])' || sel === 'button:not(:disabled)') {
          return this.find((e) => e.tagName === 'BUTTON' && !e.disabled);
        }
        return null;
      }
      addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let set = this.listeners.get(type);
        if (!set) { set = new Set(); this.listeners.set(type, set); }
        set.add(fn);
        opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
      }
      emit(type: string, ev: Record<string, unknown> = {}): void {
        const payload = { target: this, preventDefault() {}, stopPropagation() {}, stopImmediatePropagation() {}, ...ev };
        for (const fn of [...(this.listeners.get(type) ?? [])]) fn(payload);
      }
    }
    class FakeDoc {
      readonly documentElement = { dir: 'ltr' };
      readonly listeners = new Map<string, Set<Listener>>();
      hidden = false;
      readonly defaultView = {
        innerWidth: 443,
        listeners: new Map<string, Set<Listener>>(),
        addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
          if (opts?.signal?.aborted) return;
          let set = this.listeners.get(type);
          if (!set) { set = new Set(); this.listeners.set(type, set); }
          set.add(fn);
          opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
        },
        emit(type: string, ev: Record<string, unknown> = {}): void {
          for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
        },
      };
      readonly body: FakeEl;
      activeElement: FakeEl | null = null;
      constructor() { this.body = new FakeEl('body', this); }
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
      addEventListener(type: string, fn: Listener, opts?: boolean | { signal?: AbortSignal }): void {
        const sig = typeof opts === 'object' ? opts.signal : undefined;
        if (sig?.aborted) return;
        let set = this.listeners.get(type);
        if (!set) { set = new Set(); this.listeners.set(type, set); }
        set.add(fn);
        sig?.addEventListener('abort', () => set?.delete(fn), { once: true });
      }
      removeEventListener(type: string, fn: Listener): void {
        this.listeners.get(type)?.delete(fn);
      }
      emit(type: string, ev: Record<string, unknown> = {}): void {
        const payload = { target: this.body, preventDefault() {}, stopPropagation() {}, stopImmediatePropagation() {}, ...ev };
        for (const fn of [...(this.listeners.get(type) ?? [])]) fn(payload);
      }
      querySelector(sel: string): FakeEl | null {
        const live = /^\[data-focus-live="([^"]+)"\]$/.exec(sel);
        return live ? this.body.find((e) => e.getAttribute('data-focus-live') === live[1]) : null;
      }
    }

    g['HTMLElement'] = FakeEl;
    g['HTMLButtonElement'] = FakeEl;
    try {
      const doc = new FakeDoc();
      const root = doc.createElement('div');
      const rail = doc.createElement('div');
      const pages = [
        mkPage('p1', 'primary', 10),
        mkPage('p2', 'primary', 20),
        mkPage('p3', 'primary', 30),
        mkPage('p4', 'primary', 40),
        mkPage('p5', 'primary', 50),
        mkPage('p6', 'primary', 60),
        wb.SETTINGS_PAGE_DESCRIPTOR,
        mkPage('extra', 'none', 70),
      ];
      // Unpin p4 (default primary) so 6 stay pinned (no overflow at 443px) and [p4, extra] are Available.
      const layout = signal<NavLayout | null>({ pinned: [], unpinned: ['p4'] });
      const view = signal('p2');
      const unread = signal(new Map<string, { count: number; mentions?: number; waiting?: number }>());
      const chords = signal(new Map([['p2', { chord: 'Mod+2', label: 'Ctrl+2', aria: 'Control+2' }]]));
      const keyboardOpen = signal(false);
      const navigated: string[] = [];
      const pinCalls: Array<[string, boolean]> = [];
      let modeChanges = 0;
      const ac = new AbortController();
      const mounted = wb.mountWorkbenchBottombar(root as unknown as HTMLElement, {
        view,
        pages: signal(pages),
        pageUnread: unread,
        pageChords: chords,
        pendingRestartCount: signal(0),
        keyboardOpen,
        railRoot: rail as unknown as HTMLElement,
        onModeChange: () => { modeChanges += 1; },
        navigateView: (id: string) => { navigated.push(id); view.value = id; },
        dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as never,
        signal: ac.signal,
        navLayout: {
          layout,
          onSetPinned: (id: string, pinned: boolean) => {
            pinCalls.push([id, pinned]);
            const m = setPinned(pages, layout.peek(), id, pinned);
            if (m.changed) layout.value = m.layout;
            return m.changed;
          },
          onStep: (id: string, delta: -1 | 1) => {
            const m = step(pages, layout.peek(), id, delta);
            if (m.changed) layout.value = m.layout;
            return m.changed;
          },
          onReorder: () => true,
          onReset: () => { layout.value = null; return true; },
        },
      } as never);
      const nav = mounted.navElement as unknown as FakeEl;
      const custBtn = mounted.customizeButton as unknown as FakeEl;

      // Open Customize sheet: sibling interactive <imp-row> + trailing buttons (zero nested buttons).
      assert.equal(await mounted.openCustomize(), true);
      const ov = doc.body.find((e) => e.dataset['part'] === 'nav-customize-overlay')!;
      assert.ok(ov && ov.open);
      const pinnedList = ov.find((e) => e.dataset['part'] === 'nav-customize-pinned')!;
      const availList = ov.find((e) => e.dataset['part'] === 'nav-customize-available')!;
      const p2Item = pinnedList.find((e) => e.dataset['pageId'] === 'p2')!;
      const p2Open = p2Item.find((e) => e.dataset['action'] === 'nav-open')!;
      assert.equal(p2Item.getAttribute('role'), 'listitem');
      assert.ok(p2Open && p2Open.tagName === 'IMP-ROW' && p2Open.interactive, 'pinned row has interactive <imp-row>');
      assert.equal(p2Open.selected, true);
      assert.equal(p2Open.getAttribute('aria-current'), 'page');
      assert.equal(p2Open.getAttribute('aria-keyshortcuts'), 'Control+2');
      assert.equal(p2Open.findAll((e) => e.tagName === 'BUTTON').length, 0, 'zero buttons nested inside pinned <imp-row>');
      assert.equal(p2Item.findAll((e) => e.tagName === 'BUTTON').length, 3, '3 sibling trailing action buttons');

      const p4Item = availList.find((e) => e.dataset['pageId'] === 'p4')!;
      const p4Open = p4Item.find((e) => e.dataset['action'] === 'nav-open')!;
      const p4Pin = p4Item.find((e) => e.dataset['action'] === 'nav-pin')!;
      assert.ok(p4Open && p4Open.tagName === 'IMP-ROW' && p4Open.interactive, 'available row has interactive <imp-row>');
      assert.equal(p4Open.selected, false);
      assert.equal(p4Open.findAll((e) => e.tagName === 'BUTTON').length, 0, 'zero buttons nested inside available <imp-row>');
      assert.equal(p4Pin.children[0]?.name, 'pin', 'pin button uses pin icon matching pin-off');

      // Alt+ArrowDown on focused nav-open reorders and keeps focus on the moved row's nav-open.
      p2Open.focus();
      pinnedList.emit('keydown', { key: 'ArrowDown', altKey: true, target: p2Open });
      assert.equal(doc.activeElement?.dataset['action'], 'nav-open');
      assert.equal(doc.activeElement?.closest('[data-page-id]')?.dataset['pageId'], 'p2');
      assert.equal(ov.open, true);
      assert.deepEqual(navigated, []);

      // Mid-drag and non-self bubbled imp-action do not navigate.
      const p4Open2 = availList.find((e) => e.dataset['pageId'] === 'p4')!.find((e) => e.dataset['action'] === 'nav-open')!;
      p4Open2.emit('imp-action', { target: doc.createElement('span') });
      nav.dataset['dragging'] = 'true';
      p4Open2.emit('imp-action');
      delete nav.dataset['dragging'];
      assert.deepEqual(navigated, []);
      assert.equal(ov.open, true);

      // Activating unpinned p4 closes Customize and navigates without pinning.
      const layoutBefore = layout.peek();
      p4Open2.emit('imp-action');
      assert.deepEqual(navigated, ['p4']);
      assert.deepEqual(pinCalls, []);
      assert.equal(layout.peek(), layoutBefore);
      assert.equal(ov.open, false);
      assert.equal(ov.isConnected, false);
      assert.equal(custBtn.getAttribute('aria-expanded'), 'false');

      // Reopen: unpinned p4 is selected/aria-current; pinning extra keeps overlay open without navigating;
      // Edit bar closes Customize and enters bar edit mode (touch-action: none); activating pinned p1 navigates and closes.
      assert.equal(await mounted.openCustomize(), true);
      const ov2 = doc.body.find((e) => e.dataset['part'] === 'nav-customize-overlay')!;
      const p4Active = ov2.find((e) => e.dataset['pageId'] === 'p4')!.find((e) => e.dataset['action'] === 'nav-open')!;
      assert.equal(p4Active.selected, true);
      assert.equal(p4Active.getAttribute('aria-current'), 'page');
      ov2.find((e) => e.dataset['pageId'] === 'extra')!.find((e) => e.dataset['action'] === 'nav-pin')!.emit('click');
      assert.deepEqual(pinCalls, [['extra', true]]);
      assert.equal(ov2.open, true);
      assert.deepEqual(navigated, ['p4']);
      const enterEditViaCustomize = async (): Promise<void> => {
        assert.equal(await mounted.openCustomize(), true);
        const cur = doc.body.find((e) => e.dataset['part'] === 'nav-customize-overlay')!;
        cur.find((e) => e.dataset['action'] === 'nav-edit-bar')!.emit('click');
        assert.equal(cur.isConnected, false, 'Edit bar closes Customize overlay');
        assert.equal(nav.dataset['editing'], 'true', 'Edit bar enters bar editing mode');
        assert.equal(Boolean(root.find((e) => e.dataset['part'] === 'nav-edit-bar')), false, 'no edit-mode strip on bottom bar');
        assert.equal(Boolean(rail.find((e) => e.dataset['part'] === 'nav-edit-bar')), false, 'no edit-mode strip on rail');
      };
      const editBarBtn = ov2.find((e) => e.dataset['action'] === 'nav-edit-bar');
      assert.ok(editBarBtn, 'Customize panel exposes 1-tap Edit bar action');
      assert.equal(nav.style['touchAction'], 'none', 'resting horizontal mobile nav uses touch-action: none');
      focusMod.resetFocusState();
      const modeChangesBefore = modeChanges;
      editBarBtn!.emit('click');
      assert.equal(ov2.isConnected, false, 'Edit bar closes Customize overlay');
      assert.equal(custBtn.getAttribute('aria-expanded'), 'false');
      assert.equal(nav.dataset['editing'], 'true', 'Edit bar enters bar editing mode');
      assert.equal(nav.style['touchAction'], 'none', 'edit mode keeps nav touch-action: none');
      assert.equal(Boolean(root.find((e) => e.dataset['part'] === 'nav-edit-bar')), false, 'edit bar toolbar removed from bottom bar');
      assert.equal(Boolean(root.find((e) => e.dataset['action'] === 'nav-edit-done')), false, 'no Done button on bottom bar');
      assert.equal(modeChanges, modeChangesBefore, 'entering strip-free edit mode skips onModeChange re-measure');
      const liveText = doc.querySelector('[data-focus-live="polite"]')?.textContent ?? '';
      assert.match(liveText, /Release or press Escape to finish/i, 'announcement reflects release-to-dismiss');
      assert.doesNotMatch(liveText, /activate an item for options/i, 'announcement drops removed tap-for-options hint');

      // Page-item pointerdown, preserve-overlays target, and open overlay keep edit mode; outside pointerdown exits.
      const p1Btn = nav.find((e) => e.dataset['slotId'] === 'p1')!;
      doc.emit('pointerdown', { target: p1Btn, button: 0, isPrimary: true, pointerType: 'touch', clientX: 100 });
      assert.equal(nav.dataset['editing'], 'true', 'primary pointerdown on page item stays in edit mode for drag');
      const preserved = doc.createElement('button');
      preserved.setAttribute('data-imp-preserve-overlays', '');
      doc.emit('pointerdown', { target: preserved, button: 0, isPrimary: true });
      assert.equal(nav.dataset['editing'], 'true', 'preserve-overlays trigger keeps edit mode');
      const modalEl = doc.createElement('div');
      doc.body.append(modalEl);
      doc.activeElement = null;
      const scopeAc = new AbortController();
      focusMod.pushFocusScope(modalEl as unknown as HTMLElement, {
        layer: 'popover', trap: false, modal: false, restoreFocus: false, signal: scopeAc.signal,
      });
      doc.emit('pointerdown', { target: doc.body, button: 0, isPrimary: true });
      doc.emit('keydown', { key: 'Escape' });
      assert.equal(nav.dataset['editing'], 'true', 'open overlay guards outside pointerdown and Escape');
      scopeAc.abort();
      modalEl.remove();
      doc.emit('pointerdown', { target: doc.body, button: 0, isPrimary: true });
      assert.equal(nav.dataset['editing'], undefined, 'outside pointerdown exits edit mode');
      assert.equal(modeChanges, modeChangesBefore, 'exiting strip-free edit mode skips onModeChange re-measure');
      assert.equal(doc.listeners.get('pointerdown')?.size ?? 0, 0, 'edit pointerdown listener cleaned up');
      assert.equal(doc.listeners.get('keydown')?.size ?? 0, 0, 'edit keydown listener cleaned up');
      assert.equal(doc.listeners.get('visibilitychange')?.size ?? 0, 0, 'edit visibilitychange listener cleaned up');
      assert.equal(doc.defaultView.listeners.get('blur')?.size ?? 0, 0, 'edit blur listener cleaned up');
      assert.equal(nav.style['touchAction'], 'none', 'resting horizontal bar keeps touch-action: none after exit');

      // Keyboard collapseIcons, nav click (keyboard activation), blur, visibilitychange(hidden), and mode switch all exit.
      await enterEditViaCustomize();
      keyboardOpen.value = true;
      assert.equal(nav.dataset['editing'], undefined, 'collapseIcons exits edit mode via editing flag');
      keyboardOpen.value = false;

      await enterEditViaCustomize();
      let clickPrevented = false;
      nav.emit('click', { target: p1Btn, detail: 0, preventDefault: () => { clickPrevented = true; } });
      assert.equal(nav.dataset['editing'], undefined, 'keyboard nav click exits edit mode');
      assert.equal(clickPrevented, false, 'keyboard nav click is not hijacked for context menu');

      await enterEditViaCustomize();
      doc.emit('visibilitychange');
      assert.equal(nav.dataset['editing'], 'true', 'visible visibilitychange keeps edit mode');
      doc.hidden = true;
      doc.emit('visibilitychange');
      doc.hidden = false;
      assert.equal(nav.dataset['editing'], undefined, 'hidden visibilitychange exits edit mode');

      await enterEditViaCustomize();
      doc.defaultView.emit('blur');
      assert.equal(nav.dataset['editing'], undefined, 'window blur exits edit mode');

      // Resize to 1280px vertical rail while editing: exits edit mode and restores pan-y.
      await enterEditViaCustomize();
      doc.defaultView.innerWidth = 1280;
      doc.defaultView.emit('resize');
      assert.equal(nav.dataset['editing'], undefined, 'mode switch exits edit mode');
      assert.equal(nav.style['touchAction'], 'pan-y', 'idle vertical rail uses touch-action: pan-y');

      // On vertical rail: Edit bar switches to none (no strip); Escape, Customize pointerdown, and openCustomize restore pan-y.
      await enterEditViaCustomize();
      assert.equal(nav.style['touchAction'], 'none', 'vertical rail edit mode uses touch-action: none');
      doc.emit('keydown', { key: 'Escape' });
      assert.equal(nav.dataset['editing'], undefined, 'Escape exits rail edit mode');
      assert.equal(nav.style['touchAction'], 'pan-y', 'vertical rail restores touch-action: pan-y after Escape');

      await enterEditViaCustomize();
      doc.emit('pointerdown', { target: custBtn, button: 0, isPrimary: true });
      assert.equal(nav.dataset['editing'], undefined, 'pointerdown on Customize exits rail edit mode');
      assert.equal(nav.style['touchAction'], 'pan-y');

      await enterEditViaCustomize();
      const openP = mounted.openCustomize();
      assert.equal(nav.dataset['editing'], undefined, 'openCustomize exits edit mode immediately');
      assert.equal(nav.style['touchAction'], 'pan-y', 'openCustomize restores rail touch-action: pan-y');
      assert.equal(await openP, true);
      mounted.closeOverlays();

      doc.defaultView.innerWidth = 443;
      doc.defaultView.emit('resize');

      assert.equal(await mounted.openCustomize(), true);
      const ov3 = doc.body.find((e) => e.dataset['part'] === 'nav-customize-overlay')!;
      ov3.find((e) => e.dataset['pageId'] === 'p1')!.find((e) => e.dataset['action'] === 'nav-open')!.emit('click');
      ov3.find((e) => e.dataset['pageId'] === 'p1')!.find((e) => e.dataset['action'] === 'nav-open')!.emit('imp-action');
      assert.deepEqual(navigated, ['p4', 'p1']);
      assert.equal(ov3.isConnected, false);

      // Resize to 320px (7 pinned -> 5 visible + 2 overflow, p4 unpinned): horizontal bar keeps touch-action: none
      // at rest; More exposes Available (1) without polluting overflowCount or data-nav-overflow-id.
      doc.defaultView.innerWidth = 320;
      for (const fn of doc.defaultView.listeners.get('resize') ?? []) fn({});
      assert.equal(nav.style['touchAction'], 'none', 'resting horizontal mobile nav uses touch-action: none');
      assert.equal(custBtn.dataset['overflow'], 'true');
      assert.equal(custBtn.dataset['overflowCount'], '2');
      // Opening More while in edit mode exits edit mode immediately.
      await enterEditViaCustomize();
      custBtn.emit('click');
      assert.equal(nav.dataset['editing'], undefined, 'openMore exits edit mode immediately');
      await new Promise((r) => setTimeout(r, 0));
      const more = doc.body.find((e) => e.dataset['part'] === 'nav-more-overlay')!;
      assert.ok(more && more.open);
      assert.equal(more.findAll((e) => e.dataset['navOverflowId'] !== undefined).length, 2);
      const moreAvail = more.find((e) => e.dataset['part'] === 'nav-more-available')!;
      assert.ok(moreAvail, 'More sheet renders nav-more-available section');
      assert.equal(moreAvail.parentNode?.hidden, false);
      const moreP4 = moreAvail.find((e) => e.dataset['pageId'] === 'p4')!.find((e) => e.dataset['action'] === 'nav-open')!;
      assert.equal(moreP4.dataset['navOverflowId'], undefined);
      assert.equal(moreP4.interactive, true);
      unread.value = new Map([['settings', { count: 3 }]]);
      assert.equal(
        moreAvail.find((e) => e.dataset['pageId'] === 'p4')!.find((e) => e.dataset['action'] === 'nav-open'),
        moreP4,
        'overflow unread tick preserves Available row DOM identity',
      );
      const ovPageId = more.findAll((e) => e.dataset['navOverflowId'] !== undefined && e.dataset['navOverflowId'] !== 'settings')[0]!.dataset['navOverflowId']!;
      unread.value = new Map([[ovPageId, { count: 5, mentions: 2, waiting: 4 }]]);
      const ovRow = more.find((e) => e.dataset['navOverflowId'] === ovPageId)!;
      assert.deepEqual(
        ovRow.findAll((e) => e.tagName === 'IMP-BADGE').map((b) => [b.dataset['kind'], b.tone, b.variant, b.textContent]),
        [['attention', 'warn', 'solid', '6']],
        'More overflow row renders single combined attention badge',
      );
      assert.equal(ovRow.find((e) => e.className.includes('imp-wb-nav-row-badges')), null, 'no .imp-wb-nav-row-badges wrapper');
      assert.match(ovRow.getAttribute('aria-label') ?? '', /\u00b7 2 unread mentions, 4 waiting on you, 3 other unread messages$/);
      unread.value = new Map([[ovPageId, { count: 60, mentions: 60, waiting: 50 }]]);
      const ovRowCapped = more.find((e) => e.dataset['navOverflowId'] === ovPageId)!;
      assert.deepEqual(
        ovRowCapped.findAll((e) => e.tagName === 'IMP-BADGE').map((b) => [b.dataset['kind'], b.tone, b.variant, b.textContent]),
        [['attention', 'warn', 'solid', '99+']],
        'More overflow row caps combined attention sum at 99+',
      );
      assert.match(ovRowCapped.getAttribute('aria-label') ?? '', /\u00b7 60 unread mentions, 50 waiting on you$/);
      unread.value = new Map([[ovPageId, { count: 120, mentions: 120 }]]);
      const ovRowMentOnly = more.find((e) => e.dataset['navOverflowId'] === ovPageId)!;
      assert.deepEqual(
        ovRowMentOnly.findAll((e) => e.tagName === 'IMP-BADGE').map((b) => [b.dataset['kind'], b.tone, b.variant, b.textContent]),
        [['attention', 'warn', 'solid', '99+']],
        'More overflow row renders plain capped mention-only attention badge',
      );
      assert.match(ovRowMentOnly.getAttribute('aria-label') ?? '', /\u00b7 120 unread mentions$/);
      moreP4.emit('imp-action');
      assert.deepEqual(navigated, ['p4', 'p1', 'p4']);
      assert.deepEqual(pinCalls, [['extra', true]], 'opening from More does not pin');
      assert.equal(more.isConnected, false);
      assert.equal(custBtn.getAttribute('aria-expanded'), 'false');

      // When all pages are pinned, nav-more-available section hides cleanly.
      layout.value = setPinned(pages, layout.peek(), 'p4', true).layout;
      custBtn.emit('click');
      await new Promise((r) => setTimeout(r, 0));
      const more2 = doc.body.find((e) => e.dataset['part'] === 'nav-more-overlay')!;
      const moreAvail2 = more2.find((e) => e.dataset['part'] === 'nav-more-available')!;
      assert.equal(moreAvail2.parentNode?.hidden, true);
      assert.equal(moreAvail2.children.length, 0);
      mounted.closeOverlays();

      // Unmount while in rail edit mode clears data-editing, listeners, and restores touch-action: pan-y.
      doc.defaultView.innerWidth = 1280;
      doc.defaultView.emit('resize');
      await enterEditViaCustomize();
      ac.abort();
      assert.equal(nav.dataset['editing'], undefined, 'unmount clears data-editing');
      assert.equal(nav.style['touchAction'], 'pan-y', 'unmount restores rail touch-action: pan-y');
      assert.equal(doc.listeners.get('pointerdown')?.size ?? 0, 0, 'unmount cleans up edit listeners');
      focusMod.resetFocusState();
    } finally {
      if (prevHtmlEl === undefined) delete g['HTMLElement']; else g['HTMLElement'] = prevHtmlEl;
      if (prevHtmlBtn === undefined) delete g['HTMLButtonElement']; else g['HTMLButtonElement'] = prevHtmlBtn;
    }
  });

  it('7. drag-off-bar removal geometry, hysteresis, perpendicular start & hold constants (task-480)', () => {
    const distFn = wbApi['computeNavOffBarDistance'] as (input: {
      readonly vertical: boolean;
      readonly rtl: boolean;
      readonly barRect: { readonly left: number; readonly right: number; readonly top: number; readonly bottom: number };
      readonly clientX: number;
      readonly clientY: number;
    }) => number;
    const zoneFn = wbApi['nextNavRemoveZone'] as (
      prevInZone: boolean,
      distancePx: number,
      armThresholdPx?: number,
      disarmThresholdPx?: number,
    ) => boolean;
    const startFn = wbApi['canStartNavDragOff'] as (input: {
      readonly vertical: boolean;
      readonly editing: boolean;
      readonly pointerType: string;
      readonly offX: number;
      readonly offY: number;
      readonly rtl?: boolean;
    }) => boolean;
    const armPx = wbApi['NAV_REMOVE_DISTANCE_PX'] as number;
    const hystPx = wbApi['NAV_REMOVE_HYSTERESIS_PX'] as number;
    const holdMs = wbApi['NAV_REMOVE_HOLD_MS'] as number;

    assert.equal(typeof distFn, 'function', 'computeNavOffBarDistance exported');
    assert.equal(typeof zoneFn, 'function', 'nextNavRemoveZone exported');
    assert.equal(typeof startFn, 'function', 'canStartNavDragOff exported');
    assert.equal(armPx, 40, 'arm distance threshold is 40px');
    assert.equal(hystPx, 24, 'hysteresis disarm threshold is 24px');
    assert.ok(hystPx > 0 && hystPx < armPx, 'hysteresis disarm threshold is strictly inside arm threshold');
    assert.equal(holdMs, 450, 'hold duration is 450ms');

    // Vertical LTR rail (left edge 0..192): dragging right increases distance; dragging left/inside is 0.
    const ltrRail = { left: 0, right: 192, top: 0, bottom: 900 };
    assert.equal(distFn({ vertical: true, rtl: false, barRect: ltrRail, clientX: 100, clientY: 120 }), 0);
    assert.equal(distFn({ vertical: true, rtl: false, barRect: ltrRail, clientX: 192, clientY: 120 }), 0);
    assert.equal(distFn({ vertical: true, rtl: false, barRect: ltrRail, clientX: 232, clientY: 120 }), 40);
    assert.equal(distFn({ vertical: true, rtl: false, barRect: ltrRail, clientX: -20, clientY: 120 }), 0);

    // Vertical RTL rail (right edge 1248..1440): dragging left increases distance; dragging right/inside is 0.
    const rtlRail = { left: 1248, right: 1440, top: 0, bottom: 900 };
    assert.equal(distFn({ vertical: true, rtl: true, barRect: rtlRail, clientX: 1300, clientY: 120 }), 0);
    assert.equal(distFn({ vertical: true, rtl: true, barRect: rtlRail, clientX: 1208, clientY: 120 }), 40);
    assert.equal(distFn({ vertical: true, rtl: true, barRect: rtlRail, clientX: 1460, clientY: 120 }), 0);

    // Horizontal mobile bottom bar (top=760..812): dragging upward increases distance; downward/inside is 0.
    const mobBar = { left: 0, right: 375, top: 760, bottom: 812 };
    assert.equal(distFn({ vertical: false, rtl: false, barRect: mobBar, clientX: 180, clientY: 780 }), 0);
    assert.equal(distFn({ vertical: false, rtl: false, barRect: mobBar, clientX: 180, clientY: 720 }), 40);
    assert.equal(distFn({ vertical: false, rtl: false, barRect: mobBar, clientX: 180, clientY: 830 }), 0);

    // Hysteresis zone transitions: enter at >= 40px, <= 20px sloppy reorder drift never arms, stay until < 24px.
    assert.equal(zoneFn(false, 0), false);
    assert.equal(zoneFn(false, 20), false, '<= 20px sloppy reorder drift stays outside removal zone');
    assert.equal(zoneFn(true, 20), false, '<= 20px disarms active hold zone');
    assert.equal(zoneFn(false, armPx - 1), false);
    assert.equal(zoneFn(false, armPx), true);
    assert.equal(zoneFn(true, armPx - 1), true, 'stays armed/holding inside hysteresis band');
    assert.equal(zoneFn(true, hystPx), true);
    assert.equal(zoneFn(true, hystPx - 1), false, 'disarms once inside hysteresis threshold');
    assert.equal(zoneFn(false, hystPx + 5), false, 'requires full armPx to re-enter after disarm');
    assert.equal(zoneFn(true, Number.NaN), false);

    // Perpendicular drag start: desktop rail allows straight-out drag in LTR (+X) and RTL (-X),
    // mobile bottom bar allows straight-up (-Y) in edit mode, and rejects non-edit vertical mouse swipe.
    assert.equal(startFn({ vertical: true, editing: false, pointerType: 'mouse', offX: 20, offY: 0, rtl: false }), true);
    assert.equal(startFn({ vertical: true, editing: false, pointerType: 'mouse', offX: -20, offY: 0, rtl: true }), true);
    assert.equal(startFn({ vertical: true, editing: false, pointerType: 'mouse', offX: -20, offY: 0, rtl: false }), false);
    assert.equal(startFn({ vertical: true, editing: false, pointerType: 'mouse', offX: 20, offY: 0, rtl: true }), false);
    assert.equal(startFn({ vertical: true, editing: false, pointerType: 'mouse', offX: 4, offY: 20, rtl: false }), true);
    assert.equal(startFn({ vertical: false, editing: true, pointerType: 'mouse', offX: 0, offY: -20, rtl: false }), true);
    assert.equal(startFn({ vertical: false, editing: true, pointerType: 'touch', offX: 0, offY: -20, rtl: false }), true);
    assert.equal(startFn({ vertical: false, editing: false, pointerType: 'mouse', offX: 0, offY: -20, rtl: false }), false);
    assert.equal(startFn({ vertical: false, editing: false, pointerType: 'mouse', offX: 20, offY: 2, rtl: false }), true);
  });

  it('8. keeps disabled .imp-wb-nav-btn opaque and WCAG-readable across variants and forced-colors with zero :has() (F26)', () => {
    const css = readFileSync(resolve(WB_UI, 'bottombar.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.doesNotMatch(css, /:has\(/, 'bottombar.css must contain zero :has() selectors');
    assert.doesNotMatch(css, /!important\b/, 'bottombar.css must contain zero !important overrides');

    const disabledMatch = css.match(/\.imp-wb-nav-btn:disabled\s*\{([^}]*)\}/s);
    assert.ok(disabledMatch, 'expected .imp-wb-nav-btn:disabled rule in bottombar.css');
    const disabledBody = disabledMatch[1]!;
    assert.doesNotMatch(disabledBody, /opacity:\s*0?\.[0-9]+/, 'disabled nav button must not apply translucent opacity');
    assert.doesNotMatch(disabledBody, /var\(--imp-fg-disabled\)/, 'disabled nav button must not use 38%-alpha --imp-fg-disabled');
    assert.match(disabledBody, /opacity:\s*1\s*;/, 'disabled nav button must explicitly set opacity: 1 to override base.css');
    assert.match(disabledBody, /color:\s*var\(--imp-fg-subtle\)\s*;/, 'disabled nav button must use opaque --imp-fg-subtle');
    assert.match(disabledBody, /background-color:\s*var\(--imp-surface-3\)\s*;/, 'disabled non-ghost/primary nav button uses muted --imp-surface-3');
    assert.match(disabledBody, /border-color:\s*var\(--imp-border-subtle\)\s*;/, 'disabled non-ghost nav button uses --imp-border-subtle');

    const primaryIdx = css.indexOf(".imp-wb-nav-btn[data-variant='primary']");
    const disabledIdx = css.indexOf('.imp-wb-nav-btn:disabled');
    assert.ok(primaryIdx >= 0 && disabledIdx > primaryIdx, '.imp-wb-nav-btn:disabled must follow primary variant to mute disabled primary');

    const ghostDisMatch = css.match(/\.imp-wb-nav-btn\[data-variant='ghost'\]:disabled\s*\{([^}]*)\}/s);
    assert.ok(ghostDisMatch, "expected .imp-wb-nav-btn[data-variant='ghost']:disabled rule");
    assert.match(ghostDisMatch[1]!, /background-color:\s*transparent\s*;/, 'disabled ghost nav button stays transparent');
    assert.match(ghostDisMatch[1]!, /border-color:\s*transparent\s*;/, 'disabled ghost nav button stays borderless');

    const afterDisabled = css.slice(disabledIdx);
    const forcedMatch = afterDisabled.match(/@media\s*\(forced-colors:\s*active\)\s*\{([\s\S]*?\})\s*\}/);
    assert.ok(forcedMatch, 'expected @media (forced-colors: active) rule after .imp-wb-nav-btn:disabled');
    assert.match(forcedMatch[1]!, /\.imp-wb-nav-btn:disabled\s*\{[^}]*color:\s*GrayText\s*;/s, 'forced-colors maps disabled nav button to GrayText');
  });

  it('9. keeps first-party default [[ui.pages]] nav strictly chat, brief & settings (task-7492)', () => {
    const normalize = wbApi['normalizeWorkbenchNavLayout'] as (raw: unknown) => NavLayout | null;
    const resolveNav = wbApi['resolveWorkbenchNav'] as <T extends NavItem>(items: readonly T[], layout: NavLayout | null) => ResolvedNav<T>;
    const pkgsDir = resolve(REPO_ROOT, 'packages');
    const found: Array<{ id: string; nav: string; navOrder: number }> = [];
    const pluginDirs = [
      resolve(REPO_ROOT, 'agent'),
      ...readdirSync(pkgsDir, { withFileTypes: true })
        .filter((entry) => entry.isDirectory())
        .map((entry) => resolve(pkgsDir, entry.name)),
    ];
    for (const pdir of pluginDirs) {
      for (const rel of ['plugin.toml', 'ui/plugin.toml']) {
        const p = resolve(pdir, rel);
        if (!existsSync(p)) continue;
        const text = readFileSync(p, 'utf8');
        const parts = text.split(/^\[\[ui\.pages\]\]\s*$/m).slice(1);
        for (const rawBlock of parts) {
          const block = rawBlock.split(/^\[/m)[0] ?? '';
          const id = /^id\s*=\s*"([^"]+)"/m.exec(block)?.[1];
          if (!id) continue;
          const nav = /^nav\s*=\s*"([^"]+)"/m.exec(block)?.[1] ?? 'primary';
          const navOrder = Number(/^nav_order\s*=\s*(\d+)/m.exec(block)?.[1] ?? '50');
          found.push({ id, nav, navOrder });
        }
      }
    }
    const items: NavItem[] = found.map((f) => ({ id: f.id, nav: f.nav as NavItem['nav'], navOrder: f.navOrder }));
    const def = resolveNav(items, null);
    assert.deepEqual(def.pinned.map((p) => p.id), ['chat', 'brief', 'settings']);
    for (const optIn of ['tasks', 'agents', 'quota', 'flywheel', 'views', 'drafts', 'runtimes', 'diff', 'computer', 'cos']) {
      assert.ok(def.unpinned.some((p) => p.id === optIn), `${optIn} must remain registered and unpinned by default`);
    }
    // User-cfg override restores the full 6-view layout and ignores unknown/reserved IDs fail-closed.
    const full = resolveNav(items, normalize({
      pinned: ['chat', 'brief', 'tasks', 'back', 'nonexistent', 'agents', 'quota', 'settings'],
      unpinned: [],
    }));
    assert.deepEqual(full.pinned.map((p) => p.id), ['chat', 'brief', 'tasks', 'agents', 'quota', 'settings']);
    assert.equal(full.customized, true);
    // User-cfg unpinned hides a default view cleanly.
    const noBrief = resolveNav(items, normalize({ pinned: ['chat', 'tasks', 'settings'], unpinned: ['brief'] }));
    assert.deepEqual(noBrief.pinned.map((p) => p.id), ['chat', 'tasks', 'settings']);
  });

  it('10. applyConfigured seeds ui.nav_rail with 0-flash hint, preserves local edits, syncs cross-device & wipes on clear (task-7492)', async () => {
    const createStore = wbApi['createWorkbenchNavLayoutStore'] as (opts: Record<string, unknown>) => {
      readonly hintKey: string;
      readonly layout: { peek(): NavLayout | null };
      hydrate(): void;
      set(next: NavLayout | null): boolean;
      applyConfigured(next: NavLayout | null, force?: boolean): boolean;
      clear(opts?: { readonly persist?: boolean }): void;
      dispose(): void;
    };
    const transport = memTrMod.createMemoryTransport({ storeId: 'default', storeUid: 'uid-cfg' });
    const mkHarness = (localBacking = makeMemStorage(), bootBacking = makeMemStorage()) => {
      const st = stateMod.createState({
        storeId: 'default',
        transport,
        storage: wb.createWorkbenchLocalStateStorage(localBacking),
        channelFactory: null,
        url: null,
      });
      const store = createStore({ state: st, instanceId: 'inst_c', principalHash: 'p1', storeId: 's1', bootStorage: bootBacking });
      return { st, store, localBacking, bootBacking };
    };

    const full6: NavLayout = { pinned: ['alpha', 'beta', 'gamma', 'delta', 'settings'], unpinned: [] };
    const full7: NavLayout = { pinned: ['alpha', 'beta', 'gamma', 'review', 'delta', 'settings'], unpinned: [] };

    // Fresh user with null config writes zero boot-hint keys.
    const h1 = mkHarness();
    await h1.st.ready;
    h1.store.hydrate();
    assert.equal(h1.store.applyConfigured(null), false);
    assert.equal(h1.store.layout.peek(), null);
    assert.equal(h1.bootBacking.getItem(h1.store.hintKey), null);
    assert.equal(h1.bootBacking.getItem(`${h1.store.hintKey}:cfg`), null);

    // Cold-boot configured layout seeds layout + synchronous boot hint.
    assert.equal(h1.store.applyConfigured(full6), true);
    assert.deepEqual(h1.store.layout.peek(), full6);
    assert.ok(h1.bootBacking.getItem(h1.store.hintKey));
    assert.ok(h1.bootBacking.getItem(`${h1.store.hintKey}:cfg`));

    // Reload paints frame-0 from boot hint and follows cross-device update when still matching lastCfg.
    const h2 = mkHarness(h1.localBacking, h1.bootBacking);
    assert.deepEqual(h2.store.layout.peek(), full6);
    await h2.st.ready;
    h2.store.hydrate();
    assert.equal(h2.store.applyConfigured(full6), false);
    assert.equal(h2.store.applyConfigured(full7), true);
    assert.deepEqual(h2.store.layout.peek(), full7);

    // Local reset does NOT snap back to unchanged server config on reload.
    h2.store.set(null);
    const h3 = mkHarness(h1.localBacking, h1.bootBacking);
    await h3.st.ready;
    h3.store.hydrate();
    assert.equal(h3.store.applyConfigured(full7), false);
    assert.equal(h3.store.layout.peek(), null);

    // Diverged local edit is preserved until force=true (explicit Settings save/reset).
    const custom: NavLayout = { pinned: ['delta', 'alpha', 'settings'], unpinned: [] };
    h3.store.set(custom);
    assert.equal(h3.store.applyConfigured(full6), false);
    assert.deepEqual(h3.store.layout.peek(), custom);
    assert.equal(h3.store.applyConfigured(full6, true), true);
    assert.deepEqual(h3.store.layout.peek(), full6);

    // Cross-device reset-to-default clears layout when matching lastCfg.
    assert.equal(h3.store.applyConfigured(null), true);
    assert.equal(h3.store.layout.peek(), null);
    assert.equal(h3.bootBacking.getItem(`${h3.store.hintKey}:cfg`), null);

    // Pre-hydrate applyConfigured defers until hydrate() so IDB-only custom layout is never clobbered.
    const h4 = mkHarness();
    await h4.st.ready;
    h4.store.hydrate();
    h4.store.set(custom);
    h4.bootBacking.removeItem(h4.store.hintKey);
    const h5 = mkHarness(h4.localBacking, h4.bootBacking);
    assert.equal(h5.store.applyConfigured(full6), false);
    await h5.st.ready;
    h5.store.hydrate();
    assert.deepEqual(h5.store.layout.peek(), custom);

    // Pre-hydrate applyConfigured seeds empty store once hydrate() runs, and clear() wipes both keys synchronously.
    const h6 = mkHarness();
    assert.equal(h6.store.applyConfigured(full6), false);
    await h6.st.ready;
    h6.store.hydrate();
    assert.deepEqual(h6.store.layout.peek(), full6);
    h6.bootBacking.setItem(`${h6.store.hintKey}:rcfg`, '1');
    h6.store.clear({ persist: true });
    assert.equal(h6.store.layout.peek(), null);
    assert.equal(h6.bootBacking.getItem(h6.store.hintKey), null);
    assert.equal(h6.bootBacking.getItem(`${h6.store.hintKey}:cfg`), null);
    assert.equal(h6.bootBacking.getItem(`${h6.store.hintKey}:rcfg`), null);
    for (const h of [h1, h2, h3, h4, h5, h6]) h.store.dispose();
  });
});
