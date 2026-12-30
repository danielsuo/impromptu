// Unit tests for standardized CRUD page creation actions in #pane-topbar:
// role='create' normalization, default inline-start-of-refresh ordering,
// top-status/switcher placement, keyboard & layout stepping,
// (instanceId, principalHash, storeId)-scoped persistence + purge wipe,
// and first-party Views/Tasks/Agents topbar sync alignment.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { Dispatcher } from '@imp/core/dispatch';
import type { ChromeSlotContribution, TopbarViewAction } from '../index';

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

const [wb, reactive, stateMod, memTrMod, idbMod, viewsCat, tasksBoard, agentSync] = await Promise.all([
  import('../index.ts'),
  import('@imp/core/reactive'),
  import('@imp/core/state'),
  import('@imp/core/transports/memory'),
  import('@imp/core/idb'),
  import('../../../views/ui/views_catalog.ts'),
  import('../../../tasks/ui/tasks_board.ts'),
  import('../../../swarm/ui/agent_sync.ts'),
]);

type Listener = (ev: Record<string, unknown>) => void;

class FakeEl {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly children: FakeEl[] = [];
  readonly listeners = new Map<string, Set<Listener>>();
  parentNode: FakeEl | null = null;
  className = '';
  id = '';
  type = '';
  title = '';
  name = '';
  size = '';
  textContent = '';
  value = '';
  open = false;
  hidden = false;
  disabled = false;
  inert = false;
  tabIndex = 0;
  isConnected = true;
  inShell = false;
  readonly events: Array<Record<string, unknown>> = [];

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  get firstElementChild(): FakeEl | null { return this.children[0] ?? null; }
  get nextSibling(): FakeEl | null {
    if (!this.parentNode) return null;
    const i = this.parentNode.children.indexOf(this);
    return i >= 0 ? (this.parentNode.children[i + 1] ?? null) : null;
  }
  closest(sel: string): FakeEl | null {
    return sel === '[data-widget="workbench.shell"]' && this.inShell ? this : null;
  }
  setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  toggleAttribute(k: string, force?: boolean): boolean {
    const want = force ?? !this.attrs.has(k);
    if (want) this.attrs.set(k, ''); else this.attrs.delete(k);
    return want;
  }
  appendChild(child: FakeEl): FakeEl {
    if (child.parentNode) child.remove();
    child.parentNode = this;
    this.children.push(child);
    return child;
  }
  append(...nodes: FakeEl[]): void { for (const n of nodes) this.appendChild(n); }
  prepend(...nodes: FakeEl[]): void {
    for (let i = nodes.length - 1; i >= 0; i--) this.insertBefore(nodes[i]!, this.children[0] ?? null);
  }
  insertBefore(child: FakeEl, ref: FakeEl | null): FakeEl {
    if (child.parentNode) child.remove();
    child.parentNode = this;
    const idx = ref ? this.children.indexOf(ref) : -1;
    if (idx < 0) this.children.push(child);
    else this.children.splice(idx, 0, child);
    return child;
  }
  replaceChildren(...nodes: FakeEl[]): void {
    for (const c of this.children) c.parentNode = null;
    this.children.length = 0;
    this.append(...nodes);
  }
  remove(): void {
    if (!this.parentNode) return;
    const idx = this.parentNode.children.indexOf(this);
    if (idx >= 0) this.parentNode.children.splice(idx, 1);
    this.parentNode = null;
  }
  addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    set.add(fn);
    opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
  }
  dispatchEvent(ev: CustomEvent<Record<string, unknown>>): boolean {
    this.events.push(ev.detail);
    return true;
  }
  focus(): void { this.ownerDocument.activeElement = this; }
  fire(type: string, extra: Record<string, unknown> = {}): boolean {
    let prevented = false;
    const ev = { type, detail: 1, target: this, preventDefault: () => { prevented = true; }, ...extra };
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
    return prevented;
  }
}

class FakeDoc {
  readonly documentElement = { dir: 'ltr' };
  activeElement: FakeEl | null = null;
  createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
  createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(tag, this); }
}

function makeMemStorage(): Storage & { readonly map: Map<string, string> } {
  const map = new Map<string, string>();
  return {
    map,
    get length() { return map.size; },
    key: (i: number) => [...map.keys()][i] ?? null,
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => { map.set(k, v); },
    removeItem: (k: string) => { map.delete(k); },
    clear: () => { map.clear(); },
  } as unknown as Storage & { readonly map: Map<string, string> };
}

const noop = (): void => {};
const wbApi = wb as Record<string, unknown>;
const viewsApi = viewsCat as Record<string, unknown>;

describe('standardized CRUD create actions', () => {
  it('1. normalizes role=create/refresh, preserves un-roled order, and orders/steps layouts cleanly', () => {
    const prefetch = (): void => {};
    const parsed = wb.parseWorkbenchViewActions({
      actions: [
        { id: 'refresh', role: 'refresh', ariaLabel: 'Refresh items', onActivate: noop },
        { id: 'new-item', role: 'create', icon: 'star', ariaLabel: 'New item', onActivate: noop, onPointerDown: prefetch },
        { id: 'export', role: 'bogus', icon: 'file', ariaLabel: 'Export', onActivate: noop, onPointerDown: 123 },
        { id: 'new-menu', role: 'create', ariaLabel: 'New from menu', hasPopup: 'menu', onActivate: noop },
        { id: 'new-inline', role: 'create', ariaLabel: 'New inline', hasPopup: null, onActivate: noop },
      ],
    });
    assert.ok(parsed);
    assert.equal(parsed.actions.length, 5);
    const a0 = parsed.actions[0] as unknown as Record<string, unknown>;
    const a1 = parsed.actions[1] as unknown as Record<string, unknown>;
    const a2 = parsed.actions[2] as unknown as Record<string, unknown>;
    const a3 = parsed.actions[3] as unknown as Record<string, unknown>;
    const a4 = parsed.actions[4] as unknown as Record<string, unknown>;
    assert.equal(a0['role'], 'refresh');
    assert.equal(a0['icon'], 'refresh-cw');
    assert.equal(a1['role'], 'create');
    assert.equal(a1['icon'], 'plus', 'role=create canonicalizes icon to plus');
    assert.equal(a1['hasPopup'], 'dialog', 'role=create defaults hasPopup to dialog');
    assert.equal(a1['onPointerDown'], prefetch);
    assert.equal(a2['role'], undefined);
    assert.equal(a2['onPointerDown'], undefined);
    assert.equal(a3['icon'], 'plus');
    assert.equal(a3['hasPopup'], 'menu');
    assert.equal(a4['hasPopup'], undefined);

    assert.equal(wbApi['DEFAULT_CREATE_PLACEMENT'], 'before-refresh');
    const orderFn = wbApi['orderTopbarViewActions'] as (
      list: readonly TopbarViewAction[],
      layout?: Record<string, unknown> | null,
    ) => readonly TopbarViewAction[];
    const stepFn = wbApi['stepTopbarActionLayout'] as (
      list: readonly TopbarViewAction[],
      cur: Record<string, unknown> | null,
      id: string,
      delta: -1 | 1,
    ) => Record<string, unknown> | null;
    const normFn = wbApi['normalizeTopbarActionLayout'] as (raw: unknown) => Record<string, unknown> | null;
    assert.equal(typeof orderFn, 'function');
    assert.equal(typeof stepFn, 'function');
    assert.equal(typeof normFn, 'function');

    const trio = [parsed.actions[0]!, parsed.actions[1]!, parsed.actions[2]!];
    assert.deepEqual(orderFn(trio).map((a) => a.id), ['export', 'new-item', 'refresh']);
    assert.deepEqual(orderFn(trio, { createPlacement: 'after-refresh' }).map((a) => a.id), ['export', 'refresh', 'new-item']);
    assert.deepEqual(orderFn(trio, { createPlacement: 'start' }).map((a) => a.id), ['new-item', 'export', 'refresh']);
    assert.deepEqual(orderFn(trio, { order: ['refresh', 'ghost', 'new-item'] }).map((a) => a.id), ['refresh', 'new-item', 'export']);

    // Un-roled list keeps declared order when uncustomized.
    const plain: TopbarViewAction[] = [
      { id: 'add', icon: 'plus', ariaLabel: 'Add', onActivate: noop },
      { id: 'san', icon: 'file', ariaLabel: 'San', onActivate: noop },
    ];
    assert.deepEqual(orderFn(plain).map((a) => a.id), ['add', 'san']);

    // Symmetric stepping across [export, new-item, refresh], [new-item, refresh], and [new-item].
    const s1 = stepFn(trio, null, 'new-item', -1);
    assert.deepEqual(s1, { order: ['new-item', 'export', 'refresh'] });
    const s2 = stepFn(trio, s1, 'new-item', -1);
    assert.deepEqual(s2, { createPlacement: 'start' });
    assert.deepEqual(stepFn(trio, s2, 'new-item', -1), s2);
    assert.deepEqual(stepFn(trio, s2, 'new-item', 1), { order: ['new-item', 'export', 'refresh'] });
    assert.equal(stepFn(trio, s1, 'new-item', 1), null);
    const s3 = stepFn(trio, null, 'new-item', 1);
    assert.deepEqual(s3, { createPlacement: 'after-refresh' });
    assert.deepEqual(stepFn(trio, s3, 'new-item', 1), s3);
    assert.equal(stepFn(trio, s3, 'new-item', -1), null);

    const pair = [parsed.actions[0]!, parsed.actions[1]!];
    assert.deepEqual(stepFn(pair, null, 'new-item', 1), { createPlacement: 'after-refresh' });
    assert.deepEqual(stepFn(pair, null, 'new-item', -1), { createPlacement: 'start' });
    assert.equal(stepFn(pair, { createPlacement: 'start' }, 'new-item', 1), null);

    const solo = [parsed.actions[1]!];
    assert.deepEqual(stepFn(solo, null, 'new-item', 1), { createPlacement: 'after-refresh' });
    assert.deepEqual(stepFn(solo, null, 'new-item', -1), { createPlacement: 'start' });

    // Normalization drops defaults, invalid values, and duplicates.
    const setCpFn = wbApi['setTopbarCreatePlacement'] as (
      list: readonly TopbarViewAction[],
      cur: Record<string, unknown> | null,
      cp: string,
    ) => Record<string, unknown> | null;
    const quad: TopbarViewAction[] = [
      { id: 'alpha', icon: 'file', ariaLabel: 'Alpha', onActivate: noop },
      ...trio,
    ];
    const customBefore = setCpFn(quad, { createPlacement: 'after-refresh', order: ['export', 'alpha', 'refresh'] }, 'before-refresh');
    assert.deepEqual(orderFn(quad, customBefore).map((a) => a.id), ['export', 'alpha', 'new-item', 'refresh']);
    assert.equal(normFn(null), null);
    assert.equal(normFn({ createPlacement: 'before-refresh', order: [] }), null);
    assert.equal(normFn({ createPlacement: 'nope', order: [1, '  '] }), null);
    assert.deepEqual(normFn({ createPlacement: 'start', order: [' a ', 'a', 'b'] }), {
      createPlacement: 'start',
      order: ['a', 'b'],
    });
  });

  it('2. mounts create immediately inline-start of refresh (empty vs visible top-status), prefetches, and moves via Alt+Arrow (LTR/RTL)', () => {
    const doc = new FakeDoc();
    const root = doc.createElement('div');
    const view = reactive.signal('views');
    const viewActions = reactive.signal<readonly TopbarViewAction[]>([]);
    const slots = reactive.signal<readonly ChromeSlotContribution[]>([]);
    const layout = reactive.signal<Record<string, unknown> | null>(null);
    const changes: Array<{ v: string; next: Record<string, unknown> | null; reason: string }> = [];
    const ac = new AbortController();

    wb.mountWorkbenchTopbar(root as unknown as HTMLElement, {
      view,
      breadcrumbs: reactive.signal([{ label: 'Views' }]),
      viewActions,
      slots,
      navigateView: noop,
      dispatcher: { dispatch: async () => ({ ok: true }) } as unknown as Dispatcher,
      signal: ac.signal,
      feedback: { enabled: reactive.signal(true), open: reactive.signal(false) },
      actionLayout: {
        layout,
        onChange: (v: string, next: Record<string, unknown> | null, reason: string) => {
          changes.push({ v, next, reason });
          layout.value = next;
        },
      },
    } as unknown as Parameters<typeof wb.mountWorkbenchTopbar>[1]);

    const bar = root.children[0]!;
    assert.equal(bar.children[0]!.id, 'imp-wb-btn-back');
    assert.equal(bar.children[1]!.dataset['part'], 'context-title');
    const right = bar.children[2]!;
    assert.equal(right.className, 'imp-wb-topbar-right');
    const idsOf = (el: FakeEl) => el.children.map((c) => c.dataset['part'] || c.dataset['action'] || c.dataset['viewActionId']);

    let prefetched = 0;
    let opened = 0;
    const mkCreate = (disabled = false) => ({
      id: 'new-class',
      role: 'create',
      icon: 'plus',
      action: 'new-class',
      ariaLabel: 'New view',
      hasPopup: 'dialog',
      disabled,
      onActivate: () => { opened += 1; },
      onPointerDown: () => { prefetched += 1; },
    }) as unknown as TopbarViewAction;
    const mkRefresh = () => ({
      id: 'refresh',
      role: 'refresh',
      icon: 'refresh-cw',
      action: 'refresh-views',
      ariaLabel: 'Refresh views',
      onActivate: noop,
    }) as unknown as TopbarViewAction;

    // Supplied in reverse [refresh, create] -> rendered [new-class, refresh], reload-ui hidden.
    viewActions.value = [mkRefresh(), mkCreate()];
    assert.deepEqual(idsOf(right), ['view-actions', 'top-status', 'reload-ui', 'feedback-trigger']);
    const actionsEl = right.children[0]!;
    assert.deepEqual(idsOf(actionsEl), ['new-class', 'refresh']);
    assert.equal(right.children[2]!.hidden, true, 'shell reload-ui hidden when view supplies refresh');
    const createBtn = actionsEl.children[0]!;
    assert.equal(createBtn.getAttribute('data-action-role'), 'create');
    assert.equal(createBtn.getAttribute('aria-haspopup'), 'dialog');

    // Primary pointerdown prefetches; right-click and disabled do not.
    createBtn.fire('pointerdown', { button: 2 });
    assert.equal(prefetched, 0);
    createBtn.fire('pointerdown', { button: 0 });
    assert.equal(prefetched, 1);
    viewActions.value = [mkRefresh(), mkCreate(true)];
    createBtn.fire('pointerdown', { button: 0 });
    createBtn.fire('click');
    assert.equal(prefetched, 1);
    assert.equal(opened, 0);
    viewActions.value = [mkRefresh(), mkCreate(false)];

    // Visible top-status slot moves CRUD view-actions right before reload-ui so + stays adjacent to refresh.
    slots.value = [{ id: 's1', plugin: 'p', region: 'top-status', order: 10, icon: 'info', ariaLabel: 'Info', action: { kind: 'command', commandId: 'p.info' } }];
    assert.deepEqual(idsOf(right), ['top-status', 'view-actions', 'reload-ui', 'feedback-trigger']);
    slots.value = [];
    assert.deepEqual(idsOf(right), ['view-actions', 'top-status', 'reload-ui', 'feedback-trigger']);

    // Alt+ArrowRight (LTR) moves create after view refresh while keeping focus & DOM identity.
    createBtn.focus();
    assert.equal(createBtn.fire('keydown', { key: 'ArrowRight', altKey: true }), true);
    assert.deepEqual(idsOf(actionsEl), ['refresh', 'new-class']);
    assert.equal(actionsEl.children[1], createBtn);
    assert.equal(doc.activeElement, createBtn);

    // RTL flips Alt+Arrow: Alt+ArrowRight moves toward inline-start (back to default, then start).
    doc.documentElement.dir = 'rtl';
    assert.equal(createBtn.fire('keydown', { key: 'ArrowRight', altKey: true }), true);
    assert.equal(layout.peek(), null);
    assert.deepEqual(idsOf(actionsEl), ['new-class', 'refresh']);
    assert.equal(createBtn.fire('keydown', { key: 'ArrowRight', altKey: true }), true);
    assert.equal(bar.dataset['createPlacement'], 'start');
    assert.deepEqual(
      bar.children.map((c) => c.dataset['part'] || c.className || c.tagName),
      ['nav-back', 'context-title', 'view-actions-create', 'imp-wb-topbar-right', 'IMP-TOOLTIP'],
    );
    assert.equal(bar.children[2]!.children[0], createBtn);
    assert.deepEqual(idsOf(actionsEl), ['refresh']);

    // Solo CRUD action (no view refresh, e.g. tasks) with after-refresh sits between reload-ui and feedback.
    doc.documentElement.dir = 'ltr';
    view.value = 'tasks';
    layout.value = { createPlacement: 'after-refresh' };
    viewActions.value = [{
      id: 'new-task', role: 'create', icon: 'plus', action: 'new-task', ariaLabel: 'New task', hasPopup: 'dialog', onActivate: noop,
    } as unknown as TopbarViewAction];
    assert.deepEqual(idsOf(right), ['top-status', 'reload-ui', 'view-actions-create', 'feedback-trigger']);
    assert.equal(right.children[1]!.hidden, false);
    assert.equal(changes.length, 3);

    // Resetting restores default with zero extra wrapper.
    layout.value = null;
    assert.equal(bar.dataset['createPlacement'], undefined);
    assert.deepEqual(idsOf(right), ['view-actions', 'top-status', 'reload-ui', 'feedback-trigger']);
    ac.abort();
  });

  it('3. scopes persisted action layouts per (instanceId, principalHash, storeId) and wipes on purgeInstance', async () => {
    const createStore = wbApi['createWorkbenchActionLayoutStore'] as (opts: Record<string, unknown>) => {
      readonly hintKey: string;
      readonly layouts: { peek(): Record<string, Record<string, unknown>> };
      hydrate(): void;
      get(viewId: string): Record<string, unknown> | null;
      set(viewId: string, next: Record<string, unknown> | null): boolean;
      replaceAll(next: Record<string, Record<string, unknown>>): void;
      clear(opts?: { readonly persist?: boolean }): void;
      dispose(): void;
    };
    assert.equal(typeof createStore, 'function');
    assert.equal(wbApi['WORKBENCH_ACTION_LAYOUT_KEY'], 'workbench.topbar.action_layout.v1');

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
    for (const p of [a, bPrincipal, bStore, bInst]) p.hydrate();

    assert.equal(a.set('views', { createPlacement: 'after-refresh' }), true);
    assert.equal(a.set('__proto__', { createPlacement: 'start' }), false);
    assert.equal(bInst.set('views', { createPlacement: 'start' }), true);
    assert.deepEqual(a.get('views'), { createPlacement: 'after-refresh' });
    assert.equal(a.get('tasks'), null, 'uncustomized view defaults to null (before-refresh)');
    assert.equal(bPrincipal.get('views'), null, 'isolated by principalHash');
    assert.equal(bStore.get('views'), null, 'isolated by storeId');
    assert.deepEqual(bInst.get('views'), { createPlacement: 'start' });
    assert.ok(bootBacking.getItem(a.hintKey));

    // Frame-0 boot hint hydrates before state.ready.
    const st2 = mkState();
    const aReload = createStore({ state: st2, instanceId: 'inst_a', principalHash: 'p1', storeId: 's1', bootStorage: bootBacking });
    assert.deepEqual(aReload.get('views'), { createPlacement: 'after-refresh' });
    await st2.ready;
    aReload.hydrate();
    assert.deepEqual(aReload.get('views'), { createPlacement: 'after-refresh' });

    // purgeInstance wipes inst_a boot hint synchronously while keeping inst_b intact.
    const t0 = performance.now();
    aReload.clear({ persist: false });
    await idbMod.purgeInstance('inst_a', { localStorage: bootBacking, sessionStorage: null, indexedDB: null });
    assert.ok(performance.now() - t0 <= 100);
    assert.equal(aReload.get('views'), null);
    assert.equal(bootBacking.getItem(a.hintKey), null);
    assert.ok(bootBacking.getItem(bInst.hintKey), 'sibling instance preserved');

    // Reset + replaceAll undo round-trip.
    const snap = bInst.layouts.peek();
    assert.equal(bInst.set('views', null), true);
    assert.equal(bInst.get('views'), null);
    assert.equal(bootBacking.getItem(bInst.hintKey), null);
    bInst.replaceAll(snap);
    assert.deepEqual(bInst.get('views'), { createPlacement: 'start' });

    for (const p of [a, bPrincipal, bStore, bInst, aReload]) p.dispose();
    st1.dispose();
    st2.dispose();
  });

  it('4. aligns Views, Tasks, and Agents topbar sync on canonical role=create + New <entity>', () => {
    const doc = new FakeDoc();
    const ac = new AbortController();

    // Views in-shell + standalone.
    const mkViewsSync = viewsApi['createViewsTopbarSync'] as (opts: Record<string, unknown>) => {
      sync(s: { inViews: boolean; hideTrigger: boolean; offline: boolean; loading: boolean }): boolean;
    };
    assert.equal(typeof mkViewsSync, 'function');
    const vWrap = doc.createElement('section');
    vWrap.inShell = true;
    const vActs = doc.createElement('div');
    const vNew = doc.createElement('imp-button');
    const vRef = doc.createElement('imp-button');
    vNew.dataset['action'] = 'new-class';
    vRef.dataset['action'] = 'refresh-views';
    const onCreate = (): void => {};
    const onRefresh = (): void => {};
    const onPrefetch = (): void => {};
    const vSync = mkViewsSync({
      wrap: vWrap, actionsEl: vActs, newBtn: vNew, refreshBtn: vRef,
      signal: ac.signal, onCreate, onRefresh, onPrefetchCreate: onPrefetch,
    });
    assert.equal(vSync.sync({ inViews: true, hideTrigger: false, offline: false, loading: false }), true);
    assert.equal(vActs.hidden, true);
    assert.equal(vNew.hidden, true);
    assert.equal(vRef.hidden, true);
    assert.equal(vNew.dataset['action'], undefined);
    assert.equal(vRef.dataset['action'], undefined);
    assert.equal(vWrap.events.length, 1);
    const vActions = vWrap.events[0]!['actions'] as Array<Record<string, unknown>>;
    assert.deepEqual(vActions.map((x) => [x['id'], x['role'], x['icon'], x['action']]), [
      ['new-class', 'create', 'plus', 'new-class'],
      ['refresh', 'refresh', 'refresh-cw', 'refresh-views'],
    ]);
    assert.equal(vActions[0]!['ariaLabel'], 'New view');
    assert.equal(vActions[0]!['title'], 'New view');
    assert.equal(vActions[0]!['hasPopup'], 'dialog');
    assert.equal(vActions[0]!['onPointerDown'], onPrefetch);
    assert.equal(vActions[0]!['disabled'], false);

    // Dedup, offline, mobile detail clear, restore.
    vSync.sync({ inViews: true, hideTrigger: false, offline: false, loading: false });
    assert.equal(vWrap.events.length, 1);
    vSync.sync({ inViews: true, hideTrigger: false, offline: true, loading: false });
    const vOff = vWrap.events.at(-1)!['actions'] as Array<Record<string, unknown>>;
    assert.equal(vOff[0]!['disabled'], true);
    assert.equal(vOff[0]!['title'], 'Unavailable offline');
    assert.equal(vOff[1]!['disabled'], true);
    vSync.sync({ inViews: true, hideTrigger: true, offline: false, loading: false });
    assert.deepEqual(vWrap.events.at(-1)!['actions'], []);
    vSync.sync({ inViews: true, hideTrigger: false, offline: false, loading: true });
    const vBack = vWrap.events.at(-1)!['actions'] as Array<Record<string, unknown>>;
    assert.equal(vBack[0]!['onActivate'], onCreate);
    assert.equal(vBack[1]!['loading'], true);

    // Standalone restores inline buttons and data-action hooks without dispatching.
    const sWrap = doc.createElement('section');
    const sActs = doc.createElement('div');
    const sNew = doc.createElement('imp-button');
    const sRef = doc.createElement('imp-button');
    const sSync = mkViewsSync({
      wrap: sWrap, actionsEl: sActs, newBtn: sNew, refreshBtn: sRef,
      signal: ac.signal, onCreate, onRefresh,
    });
    assert.equal(sSync.sync({ inViews: true, hideTrigger: false, offline: false, loading: false }), false);
    assert.equal(sActs.hidden, false);
    assert.equal(sNew.dataset['action'], 'new-class');
    assert.equal(sRef.dataset['action'], 'refresh-views');
    assert.equal(sWrap.events.length, 0);

    // Tasks & Agents emit role='create' and New <entity>.
    const tWrap = doc.createElement('div');
    tWrap.inShell = true;
    const tSync = tasksBoard.createTasksTopbarSync({
      wrap: tWrap as never,
      bar: doc.createElement('div') as never,
      addBtn: doc.createElement('imp-button') as never,
      filterBox: doc.createElement('imp-filter-box') as never,
      signal: ac.signal,
      isActive: () => false,
      onAdd: noop,
    });
    tSync.sync({ inTasks: true, hideTrigger: false });
    const tAct = (tWrap.events[0]!['actions'] as Array<Record<string, unknown>>)[0]!;
    assert.equal(tAct['role'], 'create');
    assert.equal(tAct['icon'], 'plus');
    assert.equal(tAct['ariaLabel'], 'New task');
    assert.equal(tAct['hasPopup'], 'dialog');

    const aWrap = doc.createElement('div');
    aWrap.inShell = true;
    const aSync = agentSync.createAgentsTopbarSync({
      wrap: aWrap as never,
      bar: doc.createElement('div') as never,
      tools: doc.createElement('div') as never,
      addBtn: doc.createElement('imp-button') as never,
      filterBox: doc.createElement('imp-filter-box') as never,
      signal: ac.signal,
      getQuery: () => '',
      onAdd: noop,
    });
    aSync.syncRoster(false);
    const aAct = (aWrap.events[0]!['actions'] as Array<Record<string, unknown>>)[0]!;
    assert.equal(aAct['role'], 'create');
    assert.equal(aAct['icon'], 'plus');
    assert.equal(aAct['ariaLabel'], 'New agent');
    assert.equal(aAct['title'], 'New agent');
    assert.equal(aAct['hasPopup'], 'dialog');
    ac.abort();
  });
});
