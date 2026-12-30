// Comprehensive unit & DOM integration tests for Multi-User M5.1 Shared Spaces Workbench UI (`specs/multi-user.md`):
// 0-chrome-at-N=1, ?store= routing & Escape unwind, Omnibox /space & > & space:<alias>, outbound noopener Linked Workbenches,
// Personal fail-safe write default & Shared · <Space> audience pill, X-Imp-Store-Uid / cross-space guards,
// (storeId, targetId) draft & OfflineCache isolation, and degraded space FSM keeping Personal live.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { Dispatcher } from '@imp/core/dispatch';
import type { StateController } from '@imp/core/state';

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

type Listener = (ev: Record<string, unknown>) => void;

class FakeEl {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly style = { setProperty: () => {}, removeProperty: () => {} };
  readonly children: FakeEl[] = [];
  readonly listeners = new Map<string, Set<Listener>>();
  parentNode: FakeEl | null = null;
  className = '';
  id = '';
  type = '';
  title = '';
  name = '';
  size = '';
  tone = '';
  side = '';
  detents: number[] = [];
  activeDetent = 0;
  modal = false;
  dismissible = true;
  trigger = '';
  placement = '';
  anchor: FakeEl | null = null;
  href = '';
  target: unknown = null;
  rel = '';
  placeholder = '';
  mode = '';
  providers: unknown[] = [];
  popupOpen = false;
  loading = false;
  _text = '';
  value = '';
  open = false;
  hidden = false;
  disabled = false;
  inert = false;
  tabIndex = 0;
  isConnected = true;
  selectionStart = 0;
  selectionEnd = 0;
  inputElement: FakeEl | null = null;

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
    if (this.tagName === 'IMP-OMNIBOX') {
      const inp = new FakeEl('input', doc);
      this.inputElement = inp;
    }
  }
  get textContent(): string {
    return this.children.length === 0 ? this._text : this._text + this.children.map((c) => c.textContent).join('');
  }
  set textContent(v: string) {
    for (const c of [...this.children]) c.parentNode = null;
    this.children.length = 0;
    this._text = String(v ?? '');
  }
  get firstElementChild(): FakeEl | null { return this.children[0] ?? null; }
  get nextSibling(): FakeEl | null {
    if (!this.parentNode) return null;
    const i = this.parentNode.children.indexOf(this);
    return i >= 0 ? (this.parentNode.children[i + 1] ?? null) : null;
  }
  append(...nodes: (FakeEl | string)[]): void {
    for (const n of nodes) {
      if (typeof n === 'string') { this._text += n; continue; }
      if (n.parentNode) n.remove();
      n.parentNode = this;
      this.children.push(n);
    }
  }
  appendChild(n: FakeEl): FakeEl { this.append(n); return n; }
  insertBefore(n: FakeEl, ref: FakeEl | null): FakeEl {
    if (n.parentNode) n.remove();
    const idx = ref ? this.children.indexOf(ref) : -1;
    n.parentNode = this;
    if (idx >= 0) this.children.splice(idx, 0, n);
    else this.children.push(n);
    return n;
  }
  replaceChildren(...nodes: (FakeEl | string)[]): void {
    for (const c of [...this.children]) c.parentNode = null;
    this.children.length = 0;
    this.append(...nodes);
  }
  remove(): void {
    if (!this.parentNode) return;
    const i = this.parentNode.children.indexOf(this);
    if (i >= 0) this.parentNode.children.splice(i, 1);
    this.parentNode = null;
  }
  setAttribute(k: string, v: string): void {
    this.attrs.set(k, v);
    if (k === 'id') this.id = v;
    if (k.startsWith('data-')) {
      const prop = k.slice(5).replace(/-([a-z])/g, (_, c: string) => c.toUpperCase());
      this.dataset[prop] = v;
    }
  }
  getAttribute(k: string): string | null {
    if (k === 'id' && this.id) return this.id;
    return this.attrs.get(k) ?? null;
  }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  addEventListener(type: string, fn: Listener, opts?: { readonly once?: boolean; readonly signal?: AbortSignal }): void {
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    const wrap: Listener = opts?.once ? (ev) => { set!.delete(wrap); fn(ev); } : fn;
    set.add(wrap);
    opts?.signal?.addEventListener('abort', () => set!.delete(wrap), { once: true });
  }
  removeEventListener(type: string, fn: Listener): void { this.listeners.get(type)?.delete(fn); }
  dispatchEvent(ev: Record<string, unknown>): boolean {
    const t = String(ev['type'] ?? '');
    const wrapped = { stopPropagation() {}, stopImmediatePropagation() {}, preventDefault() { wrapped.defaultPrevented = true; }, defaultPrevented: false, target: this, ...ev };
    for (const fn of [...(this.listeners.get(t) ?? [])]) fn(wrapped);
    return !wrapped.defaultPrevented;
  }
  click(): void { this.dispatchEvent({ type: 'click' }); }
  focus(): void { this.ownerDocument.activeElement = this; }
  blur(): void { if (this.ownerDocument.activeElement === this) this.ownerDocument.activeElement = null; }
  openAndFocus(): void { this.inputElement?.focus(); }
  setSelectionRange(s: number, e: number): void { this.selectionStart = s; this.selectionEnd = e; }
  show(): void { this.open = true; }
  hide(): void { this.open = false; }
  contains(node: unknown): boolean {
    if (node === this) return true;
    for (const c of this.children) if (c.contains(node)) return true;
    return false;
  }
  closest(sel: string): FakeEl | null {
    const m = /^\[data-part="([^"]+)"\]$/.exec(sel);
    let cur: FakeEl | null = this;
    while (cur) {
      if (m && cur.dataset['part'] === m[1]) return cur;
      if (!m && cur.tagName.toLowerCase() === sel.toLowerCase()) return cur;
      cur = cur.parentNode;
    }
    return null;
  }
  querySelectorAll(sel: string): FakeEl[] {
    const out: FakeEl[] = [];
    const walk = (el: FakeEl): void => {
      for (const c of el.children) {
        if (matchesSel(c, sel)) out.push(c);
        walk(c);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel: string): FakeEl | null { return this.querySelectorAll(sel)[0] ?? null; }
}

function matchesSel(el: FakeEl, sel: string): boolean {
  if (sel.startsWith('.')) return el.className.split(/\s+/).includes(sel.slice(1));
  const partM = /^\[data-part="([^"]+)"\]$/.exec(sel);
  if (partM) return el.dataset['part'] === partM[1];
  const actM = /^\[data-action="([^"]+)"\]$/.exec(sel);
  if (actM) return el.dataset['action'] === actM[1];
  const linkM = /^a\[data-part="([^"]+)"\]$/.exec(sel);
  if (linkM) return el.tagName === 'A' && el.dataset['part'] === linkM[1];
  return el.tagName.toLowerCase() === sel.toLowerCase();
}

class FakeDoc {
  body: FakeEl;
  documentElement: FakeEl;
  activeElement: FakeEl | null = null;
  readonly listeners = new Map<string, Set<Listener>>();
  readonly defaultView: Record<string, unknown>;
  adoptedStyleSheets: unknown[] = [];
  constructor(innerWidth = 1024) {
    this.documentElement = new FakeEl('html', this);
    this.body = new FakeEl('body', this);
    this.documentElement.append(this.body);
    this.defaultView = {
      innerWidth,
      matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
      getComputedStyle: () => ({ getPropertyValue: () => '' }),
      addEventListener: () => {},
      removeEventListener: () => {},
    };
  }
  createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
  addEventListener(type: string, fn: Listener, opts?: { readonly once?: boolean; readonly signal?: AbortSignal }): void {
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    const wrap: Listener = opts?.once ? (ev) => { set!.delete(wrap); fn(ev); } : fn;
    set.add(wrap);
    opts?.signal?.addEventListener('abort', () => set!.delete(wrap), { once: true });
  }
  removeEventListener(type: string, fn: Listener): void { this.listeners.get(type)?.delete(fn); }
  dispatchEvent(ev: Record<string, unknown>): boolean {
    const t = String(ev['type'] ?? '');
    const wrapped = { stopPropagation() {}, stopImmediatePropagation() {}, preventDefault() { wrapped.defaultPrevented = true; }, defaultPrevented: false, ...ev };
    for (const fn of [...(this.listeners.get(t) ?? [])]) fn(wrapped);
    return !wrapped.defaultPrevented;
  }
  querySelectorAll(sel: string): FakeEl[] { return this.body.querySelectorAll(sel); }
  querySelector(sel: string): FakeEl | null { return this.body.querySelector(sel); }
}

const g = globalThis as Record<string, unknown>;
if (typeof g['customElements'] === 'undefined') {
  const reg = new Map<string, unknown>();
  g['customElements'] = { get: (n: string) => reg.get(n), define: (n: string, c: unknown) => { reg.set(n, c); } };
}

const [
  pagesMod,
  shellMod,
  topbarMod,
  auxMod,
  omniBarMod,
  omniMod,
  draftsMod,
  cacheMod,
  directStoreMod,
  reactiveMod,
  dispatchMod,
  keyMod,
  idbMod,
] = await Promise.all([
  import('../pages.ts'),
  import('../shell.ts'),
  import('../topbar.ts'),
  import('../aux_views.ts'),
  import('../omnibox_bar.ts'),
  import('../omnibox.ts'),
  import('../drafts.ts'),
  import('../offline_cache.ts'),
  import('../direct_store.ts'),
  import('@imp/core/reactive'),
  import('@imp/core/dispatch'),
  import('@imp/core/key'),
  import('@imp/core/idb'),
]);

const { signal } = reactiveMod;

describe('Multi-User M5.1 Shared Spaces Workbench UI', () => {
  it('1. renders 0 space-filter DOM/pixels when N=1 and 0 Linked Workbenches, and mounts lazily at N>=2 with symmetric toggle & clean unmount', async () => {
    const doc = new FakeDoc(1280);
    const root = doc.createElement('div');
    doc.body.append(root);
    const ac = new AbortController();
    const spaces = signal<readonly import('../pages').SpaceInfo[]>([
      { id: 'default', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live', waitingForMe: 0, openApprovals: 0 },
    ]);
    const linked = signal<readonly import('../pages').LinkedWorkbenchInfo[]>([]);
    const activeSpaceId = signal('');
    const dispatcher = dispatchMod.createDispatcher();

    const tb = topbarMod.mountWorkbenchTopbar(root as unknown as HTMLElement, {
      view: signal('swarm'),
      slots: signal([]),
      navigateView: () => {},
      dispatcher,
      signal: ac.signal,
      spaces: {
        spaces,
        linkedWorkbenches: linked,
        activeSpaceId,
        onSelectSpace: (id) => { activeSpaceId.value = id; },
        openOverlay: (o) => auxMod.openSpaceFilterOverlay(o) as unknown as Promise<import('../aux_views').SpaceFilterOverlayHandle>,
      },
    });

    // N=1 & 0 linked workbenches => ZERO DOM!
    assert.equal(root.querySelector('[data-part="space-filter"]'), null);
    assert.equal(root.querySelector('[data-part="space-filter-wrap"]'), null);
    assert.equal(tb.getSpaceFilterButton(), null);

    // Upgrade to N=2 => compact inline-start filter mounts immediately before context-title!
    spaces.value = [
      { id: 'default', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live', waitingForMe: 1, openApprovals: 0 },
      { id: 'team-eng', displayName: 'Team Eng', isShared: true, isPrimary: false, storeUid: 'uid-eng', health: 'live', waitingForMe: 3, openApprovals: 1 },
    ];
    const btn = root.querySelector('[data-part="space-filter"]');
    assert.ok(btn, 'space filter trigger mounts at N >= 2');
    assert.equal(btn.getAttribute('aria-expanded'), 'false');
    assert.ok(btn.textContent.includes('All spaces'));
    assert.ok(!/store/i.test(btn.textContent), 'zero Store jargon in UI copy');

    // Symmetric open -> 2nd click closes -> 3rd click reopens
    btn.click();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(btn.getAttribute('aria-expanded'), 'true');
    const ov = doc.querySelector('[data-part="space-filter-overlay"]');
    assert.ok(ov, 'popover opens on 1st click');
    assert.equal(ov.tagName, 'IMP-POPOVER');

    btn.click();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(btn.getAttribute('aria-expanded'), 'false');
    assert.equal(doc.querySelector('[data-part="space-filter-overlay"]'), null, '2nd click closes overlay');

    btn.click();
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(btn.getAttribute('aria-expanded'), 'true');
    assert.ok(doc.querySelector('[data-part="space-filter-overlay"]'), '3rd click reopens overlay');

    // Selecting Team Eng filters, reveals clear button + attention dot for Personal
    const teamOpt = doc.querySelector('[data-part="space-option"]')
      ? doc.querySelectorAll('[data-part="space-option"]').find((el) => el.dataset['spaceId'] === 'team-eng')
      : null;
    assert.ok(teamOpt);
    teamOpt.click();
    assert.equal(activeSpaceId.peek(), 'team-eng');
    assert.ok(btn.textContent.includes('Team Eng'));
    assert.equal(btn.dataset['filtered'], 'true');
    const clr = root.querySelector('[data-part="space-filter-clear"]');
    assert.ok(clr && !clr.hidden, 'clear button visible when filtered');
    const dot = root.querySelector('[data-part="space-attention-dot"]');
    assert.ok(dot && !dot.hidden, 'attention dot shows when unfiltered-out Personal has waitingForMe > 0');

    // Clicking clear resets to All spaces
    clr.click();
    assert.equal(activeSpaceId.peek(), '');
    assert.ok(clr.hidden);

    // Dropping back to N=1 & 0 linked removes filter DOM completely
    spaces.value = [
      { id: 'default', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live', waitingForMe: 0, openApprovals: 0 },
    ];
    assert.equal(root.querySelector('[data-part="space-filter"]'), null);
    ac.abort();
  });

  it('2. mounts <imp-sheet> on mobile, renders sanitized rel="noopener noreferrer" Linked Workbenches with zero cross-origin fetch, and restores focus on Escape', async () => {
    const doc = new FakeDoc(390);
    const anchor = doc.createElement('button');
    doc.body.append(anchor);
    let fetches = 0;
    const origFetch = globalThis.fetch;
    g['fetch'] = () => { fetches++; throw new Error('cross-origin JS fetch forbidden'); };
    try {
      let selected = '';
      let managed = false;
      const ov = await auxMod.openSpaceFilterOverlay({
        anchor: anchor as unknown as HTMLElement,
        viewportWidth: 390,
        isCoarseTouch: true,
        activeSpaceId: 'default',
        spaces: [
          { id: 'default', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live', waitingForMe: 0, openApprovals: 0 },
          { id: 'team-ops', displayName: 'Team Ops', isShared: true, isPrimary: false, health: 'offline', waitingForMe: 2, openApprovals: 0 },
        ],
        linkedWorkbenches: [
          { id: 'corp', label: 'Corp Swarm', url: 'https://corp.example.com/?view=swarm', unreadCount: 4 },
          { id: 'bad', label: 'XSS Link', url: 'javascript:alert(1)' },
          { id: 'creds', label: 'Creds Link', url: 'https://user:pass@evil.example/' },
        ],
        onSelectSpace: (id) => { selected = id; },
        onManageSpaces: () => { managed = true; },
      });

      assert.equal(pagesMod.SHELL_RESERVED_SLASH_TRIGGERS.has('space'), true);
      assert.equal(ov.element.tagName, 'IMP-SHEET', 'uses <imp-sheet> on <600px mobile viewport');
      const links = doc.querySelectorAll('a[data-part="linked-workbench"]');
      assert.equal(links.length, 1, 'sanitizes javascript: and user:pass@ URLs fail-closed');
      assert.equal(links[0]!.href, 'https://corp.example.com/?view=swarm');
      assert.equal(links[0]!.target, '_blank');
      assert.equal(links[0]!.rel, 'noopener noreferrer');
      assert.equal(fetches, 0, 'zero cross-origin JS requests for Linked Workbenches');

      const offlineSub = doc.querySelectorAll('.imp-wb-sp-sub').find((e) => e.dataset['health'] === 'offline');
      assert.ok(offlineSub?.textContent.includes('Offline'), 'degraded space health shown clearly');

      // Escape closes sheet and restores focus to anchor
      const list = doc.querySelector('.imp-wb-sp-list')!;
      list.dispatchEvent({ type: 'keydown', key: 'Escape' });
      assert.equal(doc.querySelector('[data-part="space-filter-overlay"]'), null);
      assert.equal(doc.activeElement, anchor);
      assert.equal(selected, '');
      assert.equal(managed, false);
    } finally {
      g['fetch'] = origFetch;
    }
  });

  it('3. preserves ?store=<id> in RESERVED_PARAM_KEYS across views, isolates two tabs independently, and omits ?store= for All spaces / invalid ids', () => {
    const reg = pagesMod.buildWorkbenchPageRegistry([
      pagesMod.normalizeWorkbenchPageInput({ id: 'swarm', plugin: 'swarm', title: 'Swarm', description: 'Swarm', icon: 'message-circle', nav: 'primary', params: ['channel', 'thread'], scopeParam: 'channel', detailParam: 'thread', detailTitle: 'Thread', layout: 'split', widget: 'swarm.feed', detailWidget: 'swarm.thread' })!,
      pagesMod.normalizeWorkbenchPageInput({ id: 'tasks', plugin: 'tasks', title: 'Tasks', description: 'Tasks', icon: 'list', nav: 'primary', params: ['task'], detailParam: 'task', detailTitle: 'Task', layout: 'split', widget: 'tasks.board', detailWidget: 'tasks.detail' })!,
    ]);

    const r1 = shellMod.parseWorkbenchRoute(new URLSearchParams('view=swarm&store=team-eng&channel=ops'), { pages: reg, defaultView: 'swarm' });
    assert.equal(r1.params['store'], 'team-eng');
    assert.equal(r1.params['channel'], 'ops');

    const bad = shellMod.parseWorkbenchRoute(new URLSearchParams('view=swarm&store=../evil'), { pages: reg, defaultView: 'swarm' });
    assert.equal(bad.params['store'], '');
    assert.equal(bad.shouldReplaceUrl, true);

    const qs1 = shellMod.serializeWorkbenchParams(new URLSearchParams(), r1.params, reg, 'swarm');
    assert.equal(qs1.get('store'), 'team-eng');

    // Tab A vs Tab B independent URL state
    const tabA = shellMod.createMemoryUrlDriver('?view=swarm&store=team-eng');
    const tabB = shellMod.createMemoryUrlDriver('?view=tasks');
    const pA = shellMod.parseWorkbenchRoute(tabA.read(), { pages: reg, defaultView: 'swarm' }).params;
    const pB = shellMod.parseWorkbenchRoute(tabB.read(), { pages: reg, defaultView: 'swarm' }).params;
    assert.equal(pA['store'], 'team-eng');
    assert.equal(pB['store'], '');

    // Switching views preserves ?store=
    const vf = shellMod.createWorkbenchViewFilterStore({
      state: { local: () => signal(null) } as unknown as StateController,
      pages: reg,
      instanceId: 'default',
      principalHash: 'anon',
    });
    const tr = vf.resolveTransition(pA, { view: 'tasks' });
    assert.equal(tr.next.view, 'tasks');
    assert.equal(tr.next['store'], 'team-eng');
    const qsCross = shellMod.serializeWorkbenchParams(new URLSearchParams(), tr.next, reg, 'swarm');
    assert.equal(qsCross.get('store'), 'team-eng');
  });

  it('4. fail-safe defaults unscoped root writes to Personal, shows Shared · <Space> pill on shared targets, guards cross-space drafts/blobs & store_uid_mismatch, and wires X-Imp-Store-Uid', async () => {
    const doc = new FakeDoc(1024);
    const host = doc.createElement('div');
    doc.body.append(host);
    const ac = new AbortController();
    const dispatched: Array<{ cmd: string; args: Record<string, unknown> }> = [];
    const dispatcher: Dispatcher = {
      register: () => () => {},
      resolveCommand: (id) => (id === 'swarm.send' || id === 'workbench.space.set' ? ({ id } as unknown as ReturnType<Dispatcher['resolveCommand']>) : undefined),
      listCommands: () => [],
      subscribe: () => () => {},
      dispatch: async (cmd, args) => {
        dispatched.push({ cmd, args: (args ?? {}) as Record<string, unknown> });
        return { ok: true, value: { ok: true } };
      },
    } as unknown as Dispatcher;

    const spaces = signal<readonly import('../pages').SpaceInfo[]>([
      { id: 'default', displayName: 'Personal', isShared: false, isPrimary: true, storeUid: 'uid-personal', health: 'live', waitingForMe: 0, openApprovals: 0 },
      { id: 'team-eng', displayName: 'Team Eng', isShared: true, isPrimary: false, storeUid: 'uid-eng', health: 'live', waitingForMe: 0, openApprovals: 0 },
    ]);
    const targetSpace = signal<import('../omnibox').OmniboxSpaceContext>({
      id: 'default', displayName: 'Personal', isShared: false, storeUid: 'uid-personal', health: 'live',
    });

    const drafts = omniMod.createDraftStore(omniMod.createBrowserDraftPersistence({ channelFactory: null }));
    const keyEngine = keyMod.createKeyEngine({ platform: 'other', target: doc as unknown as Document, signal: ac.signal });
    const state = {
      sync: signal({ phase: 'live', lastSeq: 1, storeId: 'default', visiblePendingCount: 0 }),
      outbox: signal([]),
    } as unknown as StateController;

    const omni = omniMod.mountWorkbenchOmnibox(host as unknown as HTMLElement, {
      view: signal('swarm'),
      thread: signal(''),
      chipDismissed: signal(false),
      drafts,
      dispatcher,
      keyEngine,
      state,
      slashAliases: [],
      composer: signal({
        targetPageId: 'swarm',
        commandId: 'swarm.send',
        placeholder: 'Message...',
        supportsAttachments: true,
        getChannels: () => [{ id: 'main', label: 'general' }],
      }),
      getMentionCandidates: () => [],
      extraProviders: signal([]),
      uploadAttachment: async (f) => ({ blobId: 'b'.repeat(64), name: f.name, mime: 'text/plain', size: f.size }),
      spaces,
      linkedWorkbenches: signal([]),
      activeSpaceId: signal(''),
      targetSpace,
      primaryStoreId: 'default',
      onSwitchSpace: (id) => {
        const sp = spaces.peek().find((s) => s.id === (id || 'default'))!;
        targetSpace.value = { id: sp.id, displayName: sp.displayName, isShared: sp.isShared, storeUid: sp.storeUid, health: sp.health };
      },
      signal: ac.signal,
    });

    // Personal target => audience pill hidden!
    const pill = host.querySelector('[data-part="audience-pill"]')!;
    assert.ok(pill.hidden, 'Personal target hides Shared audience pill');

    // Type draft in Personal
    omni.element.value = 'personal note';
    omni.element.dispatchEvent({ type: 'imp-input' });
    assert.equal(omni.getActiveDraftKey(), 'omni');

    // Switch target to Shared Team Eng => pill appears & draft switches to isolated space:team-eng:omni
    targetSpace.value = { id: 'team-eng', displayName: 'Team Eng', isShared: true, storeUid: 'uid-eng', health: 'live' };
    assert.equal(pill.hidden, false, 'Shared target shows audience pill');
    assert.equal(pill.dataset['audience'], 'shared');
    assert.ok(pill.textContent.includes('Shared \u00b7 Team Eng'));
    assert.equal(omni.getActiveDraftKey(), 'space:team-eng:omni');
    assert.equal(omni.getDraftValue(), '', 'Team Eng draft is isolated from Personal draft');

    // Submitting in Team Eng stamps storeId + storeUid!
    omni.element.value = 'hello eng';
    omni.element.dispatchEvent({ type: 'imp-input' });
    omni.element.dispatchEvent({ type: 'imp-action', detail: { id: 'submit', value: 'hello eng' } });
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(dispatched.length, 1);
    assert.equal(dispatched[0]!.args['storeId'], 'team-eng');
    assert.equal(dispatched[0]!.args['storeUid'], 'uid-eng');

    // Cross-space guard: if an override key from team-eng is active while targetSpace is Personal, send MUST fail closed!
    omni.activateDraft('space:team-eng:omni', false);
    omni.element.value = 'should not leak to personal';
    omni.element.dispatchEvent({ type: 'imp-input' });
    targetSpace.value = { id: 'default', displayName: 'Personal', isShared: false, storeUid: 'uid-personal', health: 'live' };
    // Force an active space-team-eng draft override while targetSpace is default
    omni.activateDraft('space:team-eng:omni', false);
    const beforeCount = dispatched.length;
    omni.element.dispatchEvent({ type: 'imp-action', detail: { id: 'submit', value: 'should not leak to personal' } });
    await new Promise((r) => setTimeout(r, 10));
    assert.equal(dispatched.length, beforeCount, 'cross-space draft rejected fail-closed without dispatching');

    // Verify /space step completion and extractSpaceSearchToken
    assert.deepEqual(omniMod.extractSpaceSearchToken('space:team-eng latency spike'), { spaceAlias: 'team-eng', rest: 'latency spike' });
    const slashProv = omni.element.providers.find((p: unknown) => (p as { id?: string }).id === 'workbench.omnibox.slash') as { query(c: unknown): Array<{ label: string }> };
    const slashItems = slashProv.query({ trigger: '/', query: 'space ', signal: ac.signal });
    assert.ok(slashItems.some((it) => it.label === '/space team-eng'));
    assert.ok(slashItems.some((it) => it.label === '/space personal'));

    // Verify HTTP backend commitReply sends ?store_id= and X-Imp-Store-Uid header + directStoreCommit sends X-Imp-Store-Uid
    const calls: Array<{ url: string; headers: Record<string, string> }> = [];
    const mockFetch = async (u: RequestInfo | URL, init?: RequestInit): Promise<Response> => {
      const hdrs: Record<string, string> = {};
      if (init?.headers instanceof Headers) {
        for (const [k, v] of init.headers.entries()) hdrs[k.toLowerCase()] = v;
      } else if (init?.headers && typeof init.headers === 'object') {
        for (const [k, v] of Object.entries(init.headers as Record<string, string>)) hdrs[k.toLowerCase()] = v;
      }
      calls.push({ url: String(u), headers: hdrs });
      return new Response(JSON.stringify({ ok: true, seq: 9, message: { id: 'msg-1' } }), { status: 200 });
    };
    const httpBackend = shellMod.createHttpWorkbenchBackend({ client: { fetch: mockFetch, baseUrl: '', instanceId: 'default' } as never, fetch: mockFetch as typeof fetch });
    await httpBackend.commitReply({
      clientOpId: 'op-1',
      target: { kind: 'omni' },
      body: 'hi',
      mentions: [],
      attachments: [],
      storeId: 'team-eng',
      storeUid: 'uid-eng',
    });
    assert.equal(calls[0]!.url, '/api/reply?store_id=team-eng');
    assert.equal(calls[0]!.headers['x-imp-store-uid'], 'uid-eng');

    await directStoreMod.commitReplyDirect(
      { fetch: mockFetch, baseUrl: '', instanceId: 'default', isPluginAssetUrl: () => false } as never,
      { basePath: '', activeStoreId: 'default', config: { stores: [{ id: 'default', url: 'http://localhost:7701' }, { id: 'team-eng', url: 'http://localhost:7702' }] } } as never,
      { clientOpId: 'op-2', target: { kind: 'omni' }, body: 'hi', mentions: [], attachments: [], storeId: 'team-eng', storeUid: 'uid-eng' },
    );
    assert.ok(calls[1]!.url.includes('http://localhost:7702/api/v1/commit'));
    assert.equal(calls[1]!.headers['x-imp-store-uid'], 'uid-eng');

    ac.abort();
  });

  it('5. isolates drafts by (storeId, targetId), renders space badges only on shared drafts, preserves store on resume, hashes viewer_principal, and keeps Personal live when shared spaces are degraded/revoked', async () => {
    // viewer_principal hashing vs unverified user name
    assert.notEqual(
      cacheMod.computePrincipalHash('alice', true),
      cacheMod.computePrincipalHash('alice', true, 'human:alice@corp'),
    );
    assert.equal(
      cacheMod.computePrincipalHash('ignored', true, 'alice@corp'),
      cacheMod.computePrincipalHash('other', true, 'human:alice@corp'),
    );

    // (storeId, targetId) draft isolation + Drafts view filtering + resume patch
    const drafts = omniMod.createDraftStore(omniMod.createBrowserDraftPersistence({ channelFactory: null }));
    drafts.set('omni', {
      text: 'personal draft', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 100, storeId: 'default',
    });
    drafts.set('space:team-eng:thread:th-99', {
      text: 'eng thread draft', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 200, storeId: 'team-eng',
    });

    const reg = pagesMod.buildWorkbenchPageRegistry([
      pagesMod.normalizeWorkbenchPageInput({ id: 'swarm', plugin: 'swarm', title: 'Swarm', description: 'Swarm', icon: 'message-circle', nav: 'primary', params: ['channel', 'thread'], scopeParam: 'channel', detailParam: 'thread', detailTitle: 'Thread', layout: 'split', widget: 'swarm.feed', detailWidget: 'swarm.thread' })!,
    ]);
    const spacesById = new Map<string, import('../pages').SpaceInfo>([
      ['default', { id: 'default', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live', waitingForMe: 0, openApprovals: 0 }],
      ['team-eng', { id: 'team-eng', displayName: 'Team Eng', isShared: true, isPrimary: false, health: 'live', waitingForMe: 0, openApprovals: 0 }],
    ]);

    const allRows = draftsMod.buildDraftRows(drafts.snapshot(), reg, { spacesById, primaryStoreId: 'default' });
    assert.equal(allRows.length, 2);
    const engRow = allRows.find((r) => r.storeId === 'team-eng')!;
    const perRow = allRows.find((r) => r.storeId === 'default')!;
    assert.equal(engRow.isShared, true);
    assert.equal(engRow.spaceLabel, 'Team Eng');
    assert.equal(perRow.isShared, false);
    assert.equal(perRow.spaceLabel, undefined, 'Personal draft stays unbadged');

    const filteredRows = draftsMod.buildDraftRows(drafts.snapshot(), reg, { spaceFilter: 'team-eng', spacesById, primaryStoreId: 'default' });
    assert.equal(filteredRows.length, 1);
    assert.equal(filteredRows[0]!.key, 'space:team-eng:thread:th-99');

    const nav = draftsMod.resolveDraftNavigation('space:team-eng:thread:th-99', drafts.get('space:team-eng:thread:th-99'), reg, { primaryStoreId: 'default' });
    assert.equal(nav.patch['store'], 'team-eng');
    assert.equal(nav.patch['thread'], 'th-99');

    // Per-space OfflineCache partition isolation & degraded shared space does not disturb Personal
    const ac = new AbortController();
    const idbPersonal = idbMod.createIdbStorage({ instanceId: 'default', principalHash: 'p1', storeId: 'default', indexedDB: null, signal: ac.signal });
    const idbShared = idbMod.createIdbStorage({ instanceId: 'default', principalHash: 'p1', storeId: 'team-eng', indexedDB: null, signal: ac.signal });
    const cPersonal = cacheMod.createOfflineCache({ idb: idbPersonal, isOnline: () => true });
    const cShared = cacheMod.createOfflineCache({ idb: idbShared, isOnline: () => true });
    await cPersonal.putPage({ key: 'snap:swarm', kind: 'snap', scopeKey: 'snap:swarm', payload: { msg: 'personal' }, schemaVersion: 1 });
    await cShared.putPage({ key: 'snap:swarm', kind: 'snap', scopeKey: 'snap:swarm', payload: { msg: 'eng' }, schemaVersion: 1 });
    // Revoke team-eng remote cache -> Personal page remains intact!
    await cShared.clearRemoteCache({ includePinnedPages: true, includeBlobs: true });
    assert.equal((await cShared.getPage('snap:swarm')), null);
    assert.deepEqual((await cPersonal.getPage<{ msg: string }>('snap:swarm'))?.payload, { msg: 'personal' });
    cPersonal.dispose();
    cShared.dispose();
    ac.abort();
  });

  it('6. keeps aux_views.js excluded from static shell.js closure and declares 4 workbench.space.* shortcuts in plugin.toml', () => {
    const shellJs = readFileSync(resolve(WB_UI, 'dist/shell.js'), 'utf8');
    assert.ok(!/from\s+['"]\.\/aux_views\.js['"]/.test(shellJs), 'aux_views.js must never be statically imported by shell.js');
    const pluginToml = readFileSync(resolve(WB_UI, '../plugin.toml'), 'utf8');
    for (const cmd of ['workbench.space.filter', 'workbench.space.clear', 'workbench.space.next', 'workbench.space.personal']) {
      assert.ok(pluginToml.includes(cmd), `plugin.toml must declare ${cmd}`);
    }
    assert.ok(pluginToml.includes('Mod+Shift+s'), 'plugin.toml must bind Mod+Shift+s for standard/vim/emacs');
  });
});
