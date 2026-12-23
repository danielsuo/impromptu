// Unit regression tests for page-scoped search (`<imp-omnibox mode="search">`,
// `registerPageSearch`, `buildSettingsSearchItems`, `bindPageSearchViewActions`,
// `expandAncestorDisclosures`, `revealPageSearchTarget`, and `createWorkbenchPageSearch` — task-200).

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type {
  PairedDeviceSummary,
  SettingFieldView,
  SettingsSnapshot,
  TopbarViewAction,
  WorkbenchPageSearchRequest,
} from '../index';

const HERE = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(HERE, '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/core', `${sub}.ts`)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'ui/components', `${sub}.ts`)).href, context);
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

const [{ signal }, helpers, wb] = await Promise.all([
  import('@imp/core/reactive'),
  import('@imp/components/omnibox_helpers'),
  import('../index.ts'),
]);

type Listener = (ev: Record<string, unknown>) => void;

class FakeNode {
  readonly nodeType: number;
  parentElement: FakeEl | null = null;
  parentNode: FakeEl | null = null;
  textContent = '';
  constructor(nodeType: number, text = '') {
    this.nodeType = nodeType;
    this.textContent = text;
  }
}

class FakeEl extends FakeNode {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly attrs = new Map<string, string>();
  readonly dataset: Record<string, string> = {};
  readonly style: Record<string, string> = {};
  readonly children: FakeEl[] = [];
  readonly childNodes: FakeNode[] = [];
  readonly classList = { add: () => {}, remove: () => {} };
  private readonly _listeners = new Map<string, Set<Listener>>();
  id = '';
  className = '';
  type = '';
  title = '';
  name = '';
  size = '';
  hidden = false;
  disabled = false;
  open = false;
  tabIndex = -1;
  isConnected = true;
  scrollTop = 0;
  scrollHeight = 0;
  clientHeight = 0;
  rect = { left: 0, top: 0, right: 400, bottom: 40, width: 400, height: 40 };
  computed: Record<string, string> = {};
  scrollCalls: Array<{ top: number; behavior: string }> = [];
  replaceCount = 0;
  mode = 'dock';
  placeholder = '';
  providers: unknown[] = [];
  inputElement: FakeEl | null = null;
  closeCalls: boolean[] = [];
  openCalls = 0;
  toggleFn?: (force?: boolean) => boolean;
  onClickFn?: () => void;

  constructor(tag: string, doc: FakeDoc) {
    super(1);
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
    if (this.tagName === 'BUTTON' || this.tagName === 'INPUT') this.tabIndex = 0;
  }

  getAttribute(k: string): string | null {
    if (k === 'id') return this.id || null;
    if (k === 'hidden') return this.hidden ? '' : null;
    if (k === 'open') return this.open ? '' : null;
    if (k === 'data-part') return this.dataset['part'] ?? this.attrs.get(k) ?? null;
    if (k === 'data-slot') return this.dataset['slot'] ?? this.attrs.get(k) ?? null;
    if (k === 'data-key') return this.dataset['key'] ?? this.attrs.get(k) ?? null;
    if (k === 'data-state') return this.dataset['state'] ?? this.attrs.get(k) ?? null;
    return this.attrs.get(k) ?? null;
  }
  setAttribute(k: string, v: string): void {
    this.attrs.set(k, v);
    if (k === 'id') this.id = v;
    if (k === 'hidden') this.hidden = true;
    if (k === 'open') this.open = true;
    if (k === 'tabindex') this.tabIndex = Number(v);
  }
  removeAttribute(k: string): void {
    this.attrs.delete(k);
    if (k === 'hidden') this.hidden = false;
    if (k === 'open') this.open = false;
    if (k === 'tabindex') this.tabIndex = -1;
  }
  hasAttribute(k: string): boolean { return this.getAttribute(k) !== null; }
  toggleAttribute(k: string, force?: boolean): boolean {
    const next = force ?? !this.hasAttribute(k);
    if (next) this.setAttribute(k, ''); else this.removeAttribute(k);
    return next;
  }
  get attributes(): Array<{ name: string; value: string }> {
    return [...this.attrs.entries()].map(([name, value]) => ({ name, value }));
  }
  append(...nodes: FakeNode[]): void {
    for (const n of nodes) this.appendChild(n);
  }
  appendChild<T extends FakeNode>(n: T): T {
    if (n.parentElement) n.parentElement._detach(n);
    n.parentElement = this;
    n.parentNode = this;
    this.childNodes.push(n);
    if (n instanceof FakeEl) { this.children.push(n); n.isConnected = true; }
    return n;
  }
  insertBefore<T extends FakeNode>(n: T, ref: FakeNode | null): T {
    if (!ref) return this.appendChild(n);
    if (n.parentElement) n.parentElement._detach(n);
    n.parentElement = this;
    n.parentNode = this;
    const ni = this.childNodes.indexOf(ref);
    this.childNodes.splice(ni >= 0 ? ni : this.childNodes.length, 0, n);
    if (n instanceof FakeEl) {
      const ci = ref instanceof FakeEl ? this.children.indexOf(ref) : -1;
      this.children.splice(ci >= 0 ? ci : this.children.length, 0, n);
      n.isConnected = true;
    }
    return n;
  }
  replaceChildren(...nodes: FakeNode[]): void {
    this.replaceCount++;
    for (const n of [...this.childNodes]) this._detach(n);
    this.append(...nodes);
  }
  private _detach(n: FakeNode): void {
    const ni = this.childNodes.indexOf(n);
    if (ni >= 0) this.childNodes.splice(ni, 1);
    if (n instanceof FakeEl) {
      const ci = this.children.indexOf(n);
      if (ci >= 0) this.children.splice(ci, 1);
      n.isConnected = false;
    }
    n.parentElement = null;
    n.parentNode = null;
  }
  remove(): void { this.parentElement?._detach(this); }
  contains(other: unknown): boolean {
    for (let c = other as FakeNode | null; c; c = c.parentElement) if (c === this) return true;
    return false;
  }
  matches(sel: string): boolean {
    for (const raw of sel.split(',')) {
      const s = raw.trim();
      if (s === `[${helpers.PAGE_SEARCH_HOST_ATTR}]` && this.hasAttribute(helpers.PAGE_SEARCH_HOST_ATTR)) return true;
      if (s === '[data-imp-preserve-overlays]' && this.hasAttribute('data-imp-preserve-overlays')) return true;
      if (s === '[data-imp-secret]' && this.hasAttribute('data-imp-secret')) return true;
      if (s === '[hidden][id]' && this.hidden && Boolean(this.id)) return true;
      if (s === 'imp-icon' && this.tagName === 'IMP-ICON') return true;
      const part = /^\[data-part="([^"]+)"\]$/.exec(s);
      if (part && this.getAttribute('data-part') === part[1]) return true;
      const ctrl = /^\[aria-controls="([^"]+)"\]\[aria-expanded="false"\]$/.exec(s);
      if (ctrl && this.getAttribute('aria-controls') === ctrl[1] && this.getAttribute('aria-expanded') === 'false') return true;
      if (/^[a-z-]+$/.test(s) && this.tagName === s.toUpperCase()) return true;
    }
    return false;
  }
  closest(sel: string): FakeEl | null {
    for (let c: FakeEl | null = this; c; c = c.parentElement) if (c.matches(sel)) return c;
    return null;
  }
  querySelectorAll(sel: string): FakeEl[] {
    const out: FakeEl[] = [];
    const walk = (el: FakeEl): void => {
      for (const ch of el.children) {
        if (ch.matches(sel)) out.push(ch);
        walk(ch);
      }
    };
    walk(this);
    return out;
  }
  querySelector(sel: string): FakeEl | null { return this.querySelectorAll(sel)[0] ?? null; }
  getBoundingClientRect() { return { ...this.rect, x: this.rect.left, y: this.rect.top }; }
  scrollTo(opts: { top: number; behavior: string }): void {
    this.scrollTop = opts.top;
    this.scrollCalls.push(opts);
  }
  focus(): void { this.ownerDocument.activeElement = this; }
  click(): void { this.onClickFn?.(); this.dispatch('click', { detail: 1 }); }
  toggle(force?: boolean): boolean {
    if (this.toggleFn) return this.toggleFn(force);
    this.open = force ?? !this.open;
    return this.open;
  }
  addEventListener(type: string, fn: Listener, opts?: { once?: boolean; signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    let set = this._listeners.get(type);
    if (!set) { set = new Set(); this._listeners.set(type, set); }
    const wrapped: Listener = opts?.once ? (ev) => { set!.delete(wrapped); fn(ev); } : fn;
    set.add(wrapped);
    opts?.signal?.addEventListener('abort', () => set!.delete(wrapped), { once: true });
  }
  dispatch(type: string, extra: Record<string, unknown> = {}): void {
    const ev = { target: this, preventDefault: () => {}, stopPropagation: () => {}, ...extra };
    for (const fn of [...(this._listeners.get(type) ?? [])]) fn(ev);
  }
  openAndFocus(): void {
    this.openCalls++;
    this.open = true;
    this.inputElement?.focus();
  }
  closeModal(restoreFocus = true): void {
    this.closeCalls.push(restoreFocus);
    if (!this.open) return;
    this.open = false;
    this.dispatch('imp-close');
  }
}

class FakeDoc {
  readonly documentElement: FakeEl;
  readonly body: FakeEl;
  activeElement: FakeEl | null = null;
  innerWidth = 1440;
  innerHeight = 900;
  private readonly _listeners = new Map<string, Set<Listener>>();
  readonly defaultView: Record<string, unknown>;

  constructor() {
    this.documentElement = new FakeEl('html', this);
    this.body = new FakeEl('body', this);
    this.documentElement.append(this.body);
    const doc = this;
    this.defaultView = {
      get innerWidth() { return doc.innerWidth; },
      get innerHeight() { return doc.innerHeight; },
      getComputedStyle: (el: FakeEl) => ({
        ...el.computed,
        getPropertyValue: (k: string) => el.computed[k] ?? '',
      }),
      matchMedia: () => ({ matches: false }),
      addEventListener: () => {},
    };
  }
  createElement(tag: string): FakeEl {
    const el = new FakeEl(tag, this);
    if (tag === 'imp-omnibox') {
      const frame = new FakeEl('div', this); frame.dataset['part'] = 'frame';
      const bar = new FakeEl('div', this); bar.dataset['part'] = 'bar';
      const inp = new FakeEl('div', this); inp.dataset['part'] = 'input';
      const popup = new FakeEl('div', this); popup.dataset['part'] = 'popup';
      const list = new FakeEl('div', this); list.dataset['part'] = 'list';
      bar.append(inp); popup.append(list); frame.append(bar, popup); el.append(frame);
      el.inputElement = inp;
    }
    return el;
  }
  createTextNode(text: string): FakeNode { return new FakeNode(3, text); }
  querySelector(sel: string): FakeEl | null { return this.documentElement.querySelector(sel); }
  addEventListener(type: string, fn: Listener, opts?: { once?: boolean; signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    let set = this._listeners.get(type);
    if (!set) { set = new Set(); this._listeners.set(type, set); }
    const wrapped: Listener = opts?.once ? (ev) => { set!.delete(wrapped); fn(ev); } : fn;
    set.add(wrapped);
    opts?.signal?.addEventListener('abort', () => set!.delete(wrapped), { once: true });
  }
  dispatch(type: string, target: FakeEl): void {
    const ev = { target, preventDefault: () => {}, stopPropagation: () => {} };
    for (const fn of [...(this._listeners.get(type) ?? [])]) fn(ev);
  }
}

function makeField(overrides: Partial<SettingFieldView> & Pick<SettingFieldView, 'path' | 'key' | 'title'>): SettingFieldView {
  return {
    description: '',
    owner: { kind: 'core', id: 'ui' },
    control: 'string',
    schema: { type: 'string' },
    defaultValue: '',
    source: 'default',
    locked: false,
    modified: false,
    reload: 'hot',
    pendingRestart: false,
    door: 'two-way',
    ...overrides,
  };
}

describe('page-scoped omnibox helpers, Settings index, routing & controller (task-200)', () => {
  it('1. parses search mode, preserves order, scores strictly without prose noise, and skips redundant row rebuilds', () => {
    assert.equal(helpers.parseOmniboxMode('search'), 'search');
    assert.equal(helpers.parseOmniboxMode('modal'), 'modal');
    assert.equal(helpers.parseOmniboxMode('unknown'), 'dock');
    assert.equal(helpers.resolveEnterKeyHint({ enterNewline: false, search: true }), 'search');
    assert.equal(helpers.resolveEnterKeyHint({ enterNewline: false, search: true, popupAction: true }), 'go');
    assert.equal(helpers.resolveOmniboxEmptyText(0, true, true), 'No matches on this page');
    assert.equal(helpers.resolveOmniboxEmptyText(0, true, false), 'Nothing to search on this page');
    assert.equal(helpers.resolveOmniboxEmptyText(0, true, true, 'Custom empty'), 'Custom empty');
    assert.equal(helpers.resolveOmniboxEmptyText(1, true, true), 'Searching…');
    assert.equal(helpers.resolveOmniboxEmptyText(0, false, true), 'No matches — try ?, /, or @');
    assert.equal(helpers.omniboxDedupKey({ label: '/api/v1' }, '?', true), '');
    assert.equal(helpers.omniboxDedupKey({ label: '/theme' }, '?', false), 'slash:/theme');

    // Strict mode avoids scattered subsequence hits in long descriptions while keeping exact/substring/acronym hits.
    const noisy = { id: 'setting:ui.misc', label: 'Misc', description: 'alpha line prints heavy artifacts later' };
    assert.equal(helpers.scoreOmniboxCandidate('alpa', noisy, 0, 0, true), null);
    assert.ok(helpers.scoreOmniboxCandidate('heavy', noisy, 0, 0, true) !== null);
    assert.ok(helpers.scoreOmniboxCandidate('cs', { id: 'setting:ui.cs', label: 'Color scheme' }, 0, 0, true) !== null);

    const grouped = helpers.groupAndCapOmniboxResults([
      { item: { id: '1', label: 'Z item', category: 'Zeta' }, score: 100, spans: [] },
      { item: { id: '2', label: 'A item', category: 'Alpha' }, score: 100, spans: [] },
    ], { preserveOrder: true });
    assert.deepEqual(grouped.map((r) => r.item.id), ['1', '2']);

    // preserveDom: toggling active state or re-rendering identical row does not call replaceChildren again.
    const doc = new FakeDoc();
    const row = doc.createElement('div');
    const item = { id: 's1', label: 'Theme', description: 'ui.theme', badge: 'dark', icon: 'settings' };
    helpers.renderOmniboxOptionRow(doc as unknown as Document, row as unknown as HTMLDivElement, {
      uid: 1, index: 0, active: false, item, spans: [], isOneWay: false,
    });
    assert.equal(row.replaceCount, 1);
    helpers.renderOmniboxOptionRow(doc as unknown as Document, row as unknown as HTMLDivElement, {
      uid: 1, index: 0, active: true, item, spans: [], isOneWay: false,
    });
    assert.equal(row.replaceCount, 1);
    assert.equal(row.getAttribute('aria-selected'), 'true');
    helpers.renderOmniboxOptionRow(doc as unknown as Document, row as unknown as HTMLDivElement, {
      uid: 1, index: 0, active: true, item: { ...item, badge: 'light' }, spans: [], isOneWay: false,
    });
    assert.equal(row.replaceCount, 2);
  });

  it('2. registers & resolves PageSearchSource ignoring hidden hosts and cleaning up on abort', () => {
    const doc = new FakeDoc();
    const root = doc.createElement('div');
    const hiddenWrap = doc.createElement('div'); hiddenWrap.hidden = true;
    const hiddenHost = doc.createElement('div'); hiddenWrap.append(hiddenHost);
    const liveHost = doc.createElement('div');
    root.append(hiddenWrap, liveHost);

    const ac = new AbortController();
    helpers.registerPageSearch(hiddenHost as unknown as Element, { id: 'hidden', getItems: () => [] }, ac.signal);
    helpers.registerPageSearch(liveHost as unknown as Element, { id: 'live', getItems: () => [] }, ac.signal);
    assert.equal(helpers.findPageSearch(root as unknown as Element)?.id, 'live');
    ac.abort();
    assert.equal(helpers.findPageSearch(root as unknown as Element), null);
    assert.equal(liveHost.hasAttribute(helpers.PAGE_SEARCH_HOST_ATTR), false);
  });

  it('3. builds rich Settings search entries (breadcrumbs, values, enums, devices) while never leaking secrets or [REDACTED]', () => {
    const snap: SettingsSnapshot = {
      file: { path: 'config.toml', exists: true, writable: true, baseHash: 'h1', overrideCount: 1 },
      pendingRestartKeys: [],
      allowRestart: true,
      unmodeledSections: [],
      sections: [
        {
          id: 'ui.look',
          category: 'appearance',
          title: 'Theme & Display',
          order: 1,
          fields: [
            makeField({
              path: 'ui.theme',
              key: 'theme',
              title: 'Theme',
              description: 'Active visual palette',
              control: 'enum',
              schema: { type: 'string', enum: ['default', 'warm-paper', 'terminal-one-dark'] },
              defaultValue: 'default',
              effectiveValue: 'terminal-one-dark',
              modified: true,
            }),
            makeField({
              path: 'ui.logo_fg',
              key: 'logo_fg',
              title: 'Logo foreground',
              effectiveValue: '#ffffff',
            }),
          ],
        },
        {
          id: 'auth',
          category: 'general',
          title: 'Credentials',
          order: 2,
          enabledField: makeField({
            path: 'auth.enabled',
            key: 'enabled',
            title: 'Enable auth',
            control: 'boolean',
            defaultValue: false,
            effectiveValue: true,
          }),
          fields: [
            makeField({
              path: 'auth.api_key',
              key: 'api_key',
              title: 'API key',
              control: 'secret',
              effectiveValue: 'super-secret-should-never-appear',
              defaultValue: 'default-secret-never',
              secretState: { configured: true, source: 'env' },
            }),
            makeField({
              path: 'auth.headers',
              key: 'headers',
              title: 'Headers',
              control: 'record_map',
              effectiveValue: { Authorization: '[REDACTED]', 'X-Env': 'staging' },
            }),
            makeField({
              path: 'auth.token_str',
              key: 'token_str',
              title: 'Token string',
              effectiveValue: '[REDACTED]',
            }),
          ],
        },
      ],
    };
    const device: PairedDeviceSummary = {
      device_id: 'dev-42',
      label: 'Pixel Phone',
      platform: 'android',
      app_version: '1.0',
      principal: 'human:alex',
      scopes: ['owner'],
      created_at_ms: 1,
      last_seen_ms: 2,
      refresh_expires_at_ms: 3,
      revoked_at_ms: null,
      revoke_reason: null,
      current: true,
    };
    const picked: string[] = [];
    const items = wb.buildSettingsSearchItems(snap, {
      includePairedDevices: true,
      devices: [device],
      onSelectField: (f) => picked.push(f.path),
      onSelectDevice: (d) => picked.push(d.device_id),
    });

    const theme = items.find((i) => i.id === 'setting:ui.theme')!;
    assert.equal(theme.category, 'Appearance & Workbench › Theme & Display');
    assert.equal(theme.badge, 'terminal-one-dark');
    assert.ok(theme.keywords?.includes('warm-paper'));
    assert.ok(theme.keywords?.includes('Warm Paper'));
    assert.ok(theme.keywords?.includes('modified'));
    assert.ok(helpers.scoreOmniboxCandidate('warm-paper', theme, 0, 0, true) !== null);
    assert.ok(helpers.scoreOmniboxCandidate('Theme & Display', theme, 0, 0, true) !== null);

    const enabled = items.find((i) => i.id === 'setting:auth.enabled')!;
    assert.equal(enabled.badge, 'on');

    const secret = items.find((i) => i.id === 'setting:auth.api_key')!;
    assert.equal(secret.badge, 'Configured');
    assert.equal(secret.icon, 'lock');
    const serialized = JSON.stringify(items);
    assert.equal(serialized.includes('super-secret-should-never-appear'), false);
    assert.equal(serialized.includes('default-secret-never'), false);
    assert.equal(serialized.includes('[REDACTED]'), false);
    assert.ok(serialized.includes('staging'));

    const devItem = items.find((i) => i.id === 'settings-device:dev-42')!;
    assert.equal(devItem.badge, 'This device');
    void theme.onSelect?.();
    void devItem.onSelect?.();
    assert.deepEqual(picked, ['ui.theme', 'dev-42']);

    // Respects active sub-view section & modifiedOnly filters (strictly items on the current page).
    const secOnly = wb.buildSettingsSearchItems(snap, { section: 'ui.look', modifiedOnly: true });
    assert.deepEqual(secOnly.map((i) => i.id), ['setting:ui.theme']);
  });

  it('4. bindPageSearchViewActions routes icon="search" strictly to page search and preserves icon="filter"', () => {
    const doc = new FakeDoc();
    const btn = doc.createElement('button') as unknown as HTMLButtonElement;
    const origCalls: string[] = [];
    const toggles: WorkbenchPageSearchRequest[] = [];
    const filterBox = Object.assign(doc.createElement('imp-filter-box'), {
      id: 'fb-1', open: false, hidden: true, active: false,
    });
    const filterOnly: TopbarViewAction[] = [
      { id: 'filter', icon: 'filter', ariaLabel: 'Filter messages', onActivate: () => origCalls.push('funnel') },
    ];
    const bind = (list: readonly TopbarViewAction[], open = false, activeId: string | null = null) =>
      wb.bindPageSearchViewActions(list, {
        open,
        activeActionId: activeId,
        resolveControlled: (id) => (id === 'fb-1' ? (filterBox as unknown as Element) : null),
        onToggle: (req) => toggles.push(req),
      });

    assert.equal(bind(filterOnly), filterOnly, 'non-search actions returned untouched');
    bind(filterOnly)[0]!.onActivate(btn);
    assert.deepEqual(origCalls, ['funnel']);

    const searchActions: TopbarViewAction[] = [
      { id: 'filter', icon: 'search', ariaLabel: 'Filter tasks', controls: 'fb-1', indicator: true, active: true, pressed: true, expanded: true, onActivate: () => origCalls.push('legacy') },
      { id: 'add', icon: 'plus', ariaLabel: 'Add', onActivate: () => origCalls.push('add') },
    ];
    const bound = bind(searchActions);
    assert.equal(bound[0]!.hasPopup, 'dialog');
    assert.equal(bound[0]!.indicator, true, 'active-filter indicator stays lit');
    assert.equal(bound[0]!.active, false, 'active reflects overlay open state only');
    assert.equal(bound[0]!.pressed, false, 'pressed reflects overlay open state only');
    assert.equal(bound[0]!.expanded, false, 'expanded reflects overlay open state only');
    assert.equal(bound[0]!.controls, undefined, 'closed trigger omits hidden filter-box aria-controls');
    assert.equal(bound[1], searchActions[1]);

    // Closed or open/empty/active filter box always routes to page-scoped omnibox (never legacy drawer).
    bound[0]!.onActivate(btn);
    assert.equal(toggles.length, 1);
    assert.equal(toggles[0]!.actionId, 'filter');
    assert.equal(toggles[0]!.filterBox, filterBox);

    filterBox.open = true; filterBox.hidden = false; filterBox.active = false;
    bound[0]!.onActivate(btn);
    assert.deepEqual(origCalls, ['funnel']);
    assert.equal(toggles.length, 2);

    // Open overlay reflects active/aria-expanded/pressed/controls and routes toggle.
    const boundOpen = bind(searchActions, true, 'filter');
    assert.equal(boundOpen[0]!.active, true);
    assert.equal(boundOpen[0]!.expanded, true);
    assert.equal(boundOpen[0]!.pressed, true);
    assert.equal(boundOpen[0]!.controls, wb.PAGE_SEARCH_OMNIBOX_ID);
    boundOpen[0]!.onActivate(btn);
    assert.equal(toggles.length, 3);
  });

  it('5. revealPageSearchTarget expands nested disclosures, clears sticky headers, highlights, and avoids mobile input focus', () => {
    const doc = new FakeDoc();
    doc.documentElement.setAttribute('data-motion', 'reduce');
    const scroller = doc.createElement('div');
    scroller.clientHeight = 500;
    scroller.scrollHeight = 1600;
    scroller.scrollTop = 0;
    scroller.rect = { left: 0, top: 50, right: 400, bottom: 550, width: 400, height: 500 };
    scroller.computed = { overflowY: 'auto' };

    const sticky = doc.createElement('div');
    sticky.rect = { left: 0, top: 50, right: 400, bottom: 110, width: 400, height: 60 };
    sticky.computed = { position: 'sticky', top: '0px' };

    const details = doc.createElement('details');
    const sec = doc.createElement('imp-section');
    const toggleBtn = doc.createElement('button');
    toggleBtn.setAttribute('aria-controls', 'panel-1');
    toggleBtn.setAttribute('aria-expanded', 'false');
    const panel = doc.createElement('div');
    panel.id = 'panel-1';
    panel.hidden = true;
    toggleBtn.onClickFn = () => { panel.hidden = false; toggleBtn.setAttribute('aria-expanded', 'true'); };

    const row = doc.createElement('div');
    row.rect = { left: 0, top: 900, right: 400, bottom: 960, width: 400, height: 60 };
    const input = doc.createElement('input');
    input.type = 'text';
    row.append(input);
    panel.append(row);
    sec.append(toggleBtn, panel);
    details.append(sec);
    scroller.append(sticky, details);
    doc.body.append(scroller);

    const ac = new AbortController();
    const ok = wb.revealPageSearchTarget(row as unknown as HTMLElement, {
      boundary: scroller as unknown as Element,
      focusTarget: input as unknown as HTMLElement,
      highlightMs: 0,
      signal: ac.signal,
    });
    assert.equal(ok, true);
    assert.equal(details.open, true);
    assert.equal(sec.open, true);
    assert.equal(panel.hidden, false);
    assert.equal(row.hasAttribute(wb.PAGE_SEARCH_HIGHLIGHT_ATTR), true);
    // visTop = 50 + 60 + 12 = 122, desiredTop = 122 + 48 = 170 -> scrollTop = 900 - 170 = 730.
    assert.equal(scroller.scrollTop, 730);
    assert.equal(scroller.scrollCalls[0]!.behavior, 'auto');
    assert.equal(doc.activeElement, input, 'desktop focuses editable control');

    // Mobile width focuses row instead of editable input so soft keyboard stays closed; blur removes temp tabindex.
    doc.innerWidth = 443;
    wb.revealPageSearchTarget(row as unknown as HTMLElement, {
      boundary: scroller as unknown as Element,
      focusTarget: input as unknown as HTMLElement,
      highlightMs: 0,
      signal: ac.signal,
    });
    assert.equal(doc.activeElement, row);
    assert.equal(row.getAttribute('tabindex'), '-1');
    row.dispatch('blur');
    assert.equal(row.hasAttribute('tabindex'), false);
    ac.abort();
    assert.equal(row.hasAttribute(wb.PAGE_SEARCH_HIGHLIGHT_ATTR), false);
  });

  it('5b. revealPageSearchTarget re-aligns after smooth-scroll content-visibility drift and yields to user scroll', () => {
    const doc = new FakeDoc();
    doc.documentElement.setAttribute('data-motion', 'full');
    let nextRaf = 1;
    const rafs = new Map<number, () => void>();
    doc.defaultView['requestAnimationFrame'] = (cb: () => void) => {
      const id = nextRaf++;
      rafs.set(id, cb);
      return id;
    };
    doc.defaultView['cancelAnimationFrame'] = (id: number) => { rafs.delete(id); };
    const flushFrames = (count: number): void => {
      for (let i = 0; i < count; i++) {
        const batch = [...rafs.values()];
        rafs.clear();
        for (const cb of batch) cb();
      }
    };

    const scroller = doc.createElement('div');
    scroller.clientHeight = 500;
    scroller.scrollHeight = 10_000;
    scroller.scrollTop = 0;
    scroller.rect = { left: 0, top: 50, right: 400, bottom: 550, width: 400, height: 500 };
    scroller.computed = { overflowY: 'auto' };
    const sticky = doc.createElement('div');
    sticky.rect = { left: 0, top: 50, right: 400, bottom: 110, width: 400, height: 60 };
    sticky.computed = { position: 'sticky', top: '0px' };
    const row = doc.createElement('div');
    row.rect = { left: 0, top: 8000, right: 400, bottom: 8060, width: 400, height: 60 };
    scroller.append(sticky, row);
    doc.body.append(scroller);

    const ac = new AbortController();
    wb.revealPageSearchTarget(row as unknown as HTMLElement, {
      boundary: scroller as unknown as Element,
      highlightMs: 0,
      signal: ac.signal,
    });
    assert.equal(scroller.scrollCalls.length, 1);
    assert.equal(scroller.scrollCalls[0]!.behavior, 'smooth');
    // visTop = 50 + 60 + 12 = 122, desiredTop = 170 -> initial scrollTop = 7830.
    assert.equal(scroller.scrollTop, 7830);

    // Simulate content-visibility:auto shifting scrollHeight mid-scroll so scrollend stops short.
    scroller.scrollHeight = 9200;
    scroller.scrollTop = 7500;
    row.rect = { left: 0, top: 900, right: 400, bottom: 960, width: 400, height: 60 };
    scroller.dispatch('scrollend');
    assert.equal(scroller.scrollCalls.length, 2);
    assert.equal(scroller.scrollCalls[1]!.behavior, 'auto');
    assert.equal(scroller.scrollTop, 8230);

    // Second post-paint shift re-aligns once more, then settles cleanly when in view.
    row.rect = { left: 0, top: 620, right: 400, bottom: 680, width: 400, height: 60 };
    flushFrames(2);
    assert.equal(scroller.scrollCalls.length, 3);
    assert.equal(scroller.scrollTop, 8680);
    row.rect = { left: 0, top: 170, bottom: 230, right: 400, width: 400, height: 60 };
    flushFrames(2);
    assert.equal(scroller.scrollCalls.length, 3);
    assert.equal(rafs.size, 0);

    // User wheel input cancels pending settle so a later scrollend never hijacks scroll position.
    scroller.scrollCalls.length = 0;
    scroller.scrollTop = 0;
    row.rect = { left: 0, top: 4000, right: 400, bottom: 4060, width: 400, height: 60 };
    wb.revealPageSearchTarget(row as unknown as HTMLElement, {
      boundary: scroller as unknown as Element,
      highlightMs: 0,
      signal: ac.signal,
    });
    assert.equal(scroller.scrollCalls.length, 1);
    scroller.dispatch('wheel');
    scroller.scrollTop = 1200;
    row.rect = { left: 0, top: 2800, right: 400, bottom: 2860, width: 400, height: 60 };
    scroller.dispatch('scrollend');
    flushFrames(2);
    assert.equal(scroller.scrollCalls.length, 1);
    assert.equal(scroller.scrollTop, 1200);
    ac.abort();
  });

  it('6. createWorkbenchPageSearch mounts lazily, refreshes reactively, honors [data-imp-preserve-overlays], and closes on outside/re-tap/route', async () => {
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const shell = doc.createElement('div');
    const topbar = doc.createElement('div');
    topbar.rect = { left: 0, top: 0, right: 1440, bottom: 48, width: 1440, height: 48 };
    const trigger = doc.createElement('button');
    const feedback = doc.createElement('button');
    feedback.setAttribute('data-imp-preserve-overlays', '');
    const viewRoot = doc.createElement('div');
    topbar.append(trigger, feedback);
    shell.append(topbar, viewRoot);
    host.append(shell);
    doc.body.append(host);

    const ver = signal(0);
    let items = [{ id: 'a', label: 'Alpha' }];
    helpers.registerPageSearch(viewRoot as unknown as Element, {
      id: 'test.page',
      label: 'Search Settings',
      placeholder: 'Search settings…',
      version: ver,
      getItems: () => items,
    });

    const routeKey = signal('settings');
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      host: host as unknown as HTMLElement,
      shell: shell as unknown as HTMLElement,
      topbar: topbar as unknown as HTMLElement,
      getViewRoot: () => viewRoot as unknown as HTMLElement,
      getViewMeta: () => ({ view: 'settings', label: 'Settings', placeholder: 'Search…', icon: 'settings' }),
      routeKey,
      signal: ac.signal,
    });

    assert.equal(host.querySelector('imp-omnibox'), null, 'not mounted while closed');
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'search' });
    assert.equal(ctrl.open.peek(), true);
    const box = host.querySelector('imp-omnibox')!;
    assert.equal(box.mode, 'search');
    assert.equal(box.id, wb.PAGE_SEARCH_OMNIBOX_ID);
    const scrim = host.children.find((c) => c.hasAttribute('data-imp-scrim'))!;
    assert.equal(scrim.style['insetBlockStart'], '48px', 'scrim starts below topbar');
    assert.equal(scrim.getAttribute('data-focus-live'), 'scrim');

    // [data-imp-preserve-overlays] keeps overlay open.
    doc.dispatch('pointerdown', feedback);
    assert.equal(ctrl.open.peek(), true);

    // Reactive source.version update refreshes provider items in place.
    items = [{ id: 'a', label: 'Alpha' }, { id: 'b', label: 'Beta' }];
    ver.value = 1;
    await Promise.resolve();
    const prov = box.providers[0] as { query: () => Array<{ id: string }> };
    assert.deepEqual(prov.query().map((i) => i.id), ['a', 'b']);

    // Re-tapping trigger: pointerdown closes, trailing click toggle does not reopen.
    doc.dispatch('pointerdown', trigger);
    assert.equal(ctrl.open.peek(), false);
    assert.equal(host.querySelector('imp-omnibox'), null);
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'search' });
    assert.equal(ctrl.open.peek(), false, 'trailing click suppressed');

    // Next click opens; outside pointerdown closes.
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'search' });
    assert.equal(ctrl.open.peek(), true);
    doc.dispatch('pointerdown', doc.body);
    assert.equal(ctrl.open.peek(), false);

    // Route change closes without restoring focus.
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'search' });
    const box2 = host.querySelector('imp-omnibox')!;
    routeKey.value = 'agents';
    assert.equal(ctrl.open.peek(), false);
    assert.deepEqual(box2.closeCalls, [false]);
    ac.abort();
  });

  it('7. scopes thread search via registerPageSearchHost, anchors to pane header, syncs ARIA, resolves targets & expands matching disclosures', async () => {
    // resolveChatPageSearchScope isolates mobile full-screen thread (<768px) from desktop/drawer channel feed.
    assert.equal(wb.resolveChatPageSearchScope({ thread: '', viewportWidth: 443 }), 'feed');
    assert.equal(wb.resolveChatPageSearchScope({ thread: 't1', viewportWidth: 375 }), 'thread');
    assert.equal(wb.resolveChatPageSearchScope({ thread: 't1', viewportWidth: 443 }), 'thread');
    assert.equal(wb.resolveChatPageSearchScope({ thread: 't1', viewportWidth: 767 }), 'thread');
    assert.equal(wb.resolveChatPageSearchScope({ thread: 't1', viewportWidth: 443, threadHidden: true }), 'feed');
    assert.equal(wb.resolveChatPageSearchScope({ thread: 't1', viewportWidth: 768 }), 'feed');
    assert.equal(wb.resolveChatPageSearchScope({ thread: 't1', viewportWidth: 1440 }), 'feed');

    const doc = new FakeDoc();
    doc.documentElement.setAttribute('data-motion', 'reduce');
    const host = doc.createElement('div');
    const shell = doc.createElement('div');
    const topbar = doc.createElement('div');
    topbar.rect = { left: 0, top: 0, right: 1440, bottom: 48, width: 1440, height: 48 };
    const feedTrigger = doc.createElement('button');
    const feedPane = doc.createElement('div');
    const threadPane = doc.createElement('aside');
    threadPane.rect = { left: 920, top: 48, right: 1440, bottom: 800, width: 520, height: 752 };
    const threadHeader = doc.createElement('header');
    threadHeader.rect = { left: 920, top: 48, right: 1440, bottom: 84, width: 520, height: 36 };
    const threadTrigger = doc.createElement('imp-button');
    threadTrigger.setAttribute('aria-expanded', 'false');
    const replyEl = doc.createElement('article');
    const matchDetails = doc.createElement('details');
    matchDetails.textContent = 'hidden indigo-needle payload';
    const otherDetails = doc.createElement('details');
    otherDetails.textContent = 'unrelated note';
    const secretDetails = doc.createElement('details');
    secretDetails.setAttribute('data-imp-secret', '');
    secretDetails.textContent = 'secret indigo-needle';
    replyEl.append(matchDetails, otherDetails, secretDetails);
    threadHeader.append(threadTrigger);
    threadPane.append(threadHeader, replyEl);
    topbar.append(feedTrigger);
    shell.append(topbar, feedPane, threadPane);
    host.append(shell);
    doc.body.append(host);

    // No host registered yet -> hasPageSearchHost / requestPageSearch return false.
    assert.equal(helpers.hasPageSearchHost(threadPane as unknown as Element), false);
    assert.equal(helpers.requestPageSearch({ scopeRoot: threadPane as unknown as HTMLElement }), false);

    // Feed has its own source (plus attachment-only check via collectPageSearchItems).
    const feedEl = Object.assign(doc.createElement('imp-feed'), {
      pin: 'bottom',
      items: [
        { key: 'm-att', message: { id: 'm-att', author: 'alice', body: '', attachments: [{ blobId: 'b1', name: 'report.pdf', mime: 'application/pdf' }] } },
        { key: 'm-main', message: { id: 'm-main', author: 'bob', body: 'MainOnlyMessage' } },
      ],
    });
    feedPane.append(feedEl);
    const collected = wb.collectPageSearchItems(feedPane as unknown as HTMLElement, { defaultCategory: 'Chat' });
    assert.deepEqual(collected.map((i) => i.label), ['MainOnlyMessage', 'report.pdf']);
    assert.ok(collected[1]!.keywords?.includes('application/pdf'));

    const threadVer = signal(0);
    let threadItems: Array<{ id: string; label: string; resolveTarget?: () => Promise<HTMLElement | null> }> = [
      { id: 'thread:r1', label: 'Reply indigo-needle', resolveTarget: async () => replyEl as unknown as HTMLElement },
    ];
    helpers.registerPageSearch(threadPane as unknown as Element, {
      id: 'swarm.thread',
      label: 'Search thread',
      placeholder: 'Search this thread\u2026',
      emptyText: 'No matches in this thread',
      version: threadVer,
      getItems: () => threadItems,
    });

    const routeKey = signal('chat\0main\0t1\0d');
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      host: host as unknown as HTMLElement,
      shell: shell as unknown as HTMLElement,
      topbar: topbar as unknown as HTMLElement,
      getViewRoot: () => feedPane as unknown as HTMLElement,
      getViewMeta: () => ({ view: 'chat', label: 'Chat', placeholder: 'Search messages\u2026', icon: 'message-circle' }),
      routeKey,
      signal: ac.signal,
    });
    helpers.registerPageSearchHost(shell as unknown as Element, (req) => {
      ctrl.toggle({
        trigger: req.trigger ?? null,
        actionId: req.actionId ?? wb.THREAD_PAGE_SEARCH_ACTION_ID,
        filterBox: null,
        scopeRoot: req.scopeRoot,
        anchor: req.anchor ?? null,
        meta: { view: 'thread', label: 'Thread', placeholder: 'Search this thread\u2026', icon: 'message-circle' },
        syncTriggerAria: true,
      });
    }, ac.signal);

    assert.equal(helpers.hasPageSearchHost(threadTrigger as unknown as Element), true);
    assert.equal(helpers.requestPageSearch({
      scopeRoot: threadPane as unknown as HTMLElement,
      trigger: threadTrigger as unknown as HTMLElement,
      anchor: threadHeader as unknown as HTMLElement,
      actionId: wb.THREAD_PAGE_SEARCH_ACTION_ID,
    }), true);

    const box = host.querySelector('imp-omnibox')!;
    assert.equal(box.dataset['searchView'], 'thread');
    assert.equal(box.placeholder, 'Search this thread\u2026');
    assert.equal(box.dataset['emptyText'], 'No matches in this thread');
    assert.equal(box.querySelector('[data-part="page-filters"]'), null);
    assert.equal(threadTrigger.getAttribute('aria-expanded'), 'true');
    assert.equal(threadTrigger.getAttribute('aria-controls'), wb.PAGE_SEARCH_OMNIBOX_ID);

    // Anchored below threadHeader and scoped horizontally to threadPane (520px - 2*16px = 488px).
    const scrim = host.children.find((c) => c.hasAttribute('data-imp-scrim'))!;
    const frame = box.querySelector('[data-part="frame"]')!;
    assert.equal(scrim.style['insetBlockStart'], '84px');
    assert.equal(scrim.style['left'], '920px');
    assert.equal(scrim.style['inlineSize'], '520px');
    assert.equal(frame.style['insetBlockStart'], '92px');
    assert.equal(frame.style['left'], '936px');
    assert.equal(frame.style['inlineSize'], '488px');

    // Live thread reply updates provider without leaking feed items.
    threadItems = [{ id: 'thread:r2', label: 'Live reply' }, ...threadItems];
    threadVer.value = 1;
    await Promise.resolve();
    const prov = box.providers[0] as { query: (ctx: { query: string }) => Array<{ id: string; onSelect?: () => Promise<void> | void }> };
    const rows = prov.query({ query: 'indigo-needle' });
    assert.deepEqual(rows.map((r) => r.id), ['thread:r2', 'thread:r1']);

    // Selecting after overlay close invokes async resolveTarget, expands only matching non-secret <details>, focuses & highlights.
    ctrl.close(false);
    assert.equal(threadTrigger.getAttribute('aria-expanded'), 'false');
    assert.equal(threadTrigger.getAttribute('aria-controls'), null);
    await rows[1]!.onSelect!();
    assert.equal(matchDetails.open, true);
    assert.equal(otherDetails.open, false);
    assert.equal(secretDetails.open, false);
    assert.equal(replyEl.hasAttribute(wb.PAGE_SEARCH_HIGHLIGHT_ATTR), true);
    assert.equal(doc.activeElement, replyEl);

    // Switching from thread search to channel feed search keeps scopes strictly separate.
    helpers.requestPageSearch({
      scopeRoot: threadPane as unknown as HTMLElement,
      trigger: threadTrigger as unknown as HTMLElement,
      anchor: threadHeader as unknown as HTMLElement,
      actionId: wb.THREAD_PAGE_SEARCH_ACTION_ID,
    });
    ctrl.toggle({ trigger: feedTrigger as unknown as HTMLButtonElement, actionId: 'filter' });
    const feedBox = host.querySelector('imp-omnibox')!;
    assert.equal(feedBox.dataset['searchView'], 'chat');
    assert.equal(threadTrigger.getAttribute('aria-expanded'), 'false');
    const feedProv = feedBox.providers[0] as { query: (ctx: { query: string }) => Array<{ label: string }> };
    assert.deepEqual(feedProv.query({ query: '' }).map((r) => r.label), ['MainOnlyMessage', 'report.pdf']);

    // Switching or closing thread dismisses overlay; abort unregisters host.
    routeKey.value = 'chat\0main\0t2\0d';
    assert.equal(ctrl.open.peek(), false);
    ac.abort();
    assert.equal(helpers.hasPageSearchHost(threadPane as unknown as Element), false);
  });

  it('8. createWorkbenchPageSearch Clear chip clears active filters and immediately dismisses overlay', async () => {
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const shell = doc.createElement('div');
    const topbar = doc.createElement('div');
    const trigger = doc.createElement('button');
    const viewRoot = doc.createElement('div');
    topbar.append(trigger);
    shell.append(topbar, viewRoot);
    host.append(shell);
    doc.body.append(host);

    let active = true;
    let mutateRoute = false;
    const clearReasons: string[] = [];
    const routeKey = signal('tasks\0attention');
    const filterBox = {
      get active() { return active; },
      get shortcuts() { return [{ id: 'unread', label: 'Unread', active, count: 2 }]; },
      observe: () => () => {},
      toggleShortcut: () => false,
      clear: (reason = 'command') => {
        clearReasons.push(reason);
        active = false;
        if (mutateRoute) routeKey.value = 'tasks\0global';
        return true;
      },
    };
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      host: host as unknown as HTMLElement,
      shell: shell as unknown as HTMLElement,
      topbar: topbar as unknown as HTMLElement,
      getViewRoot: () => viewRoot as unknown as HTMLElement,
      getViewMeta: () => ({ view: 'tasks', label: 'Tasks', placeholder: 'Search tasks…' }),
      routeKey,
      signal: ac.signal,
    });

    // Pointer/touch click (detail: 1) clears, stops propagation, closes without restoring/refocusing input.
    ctrl.openFor({
      trigger: trigger as unknown as HTMLButtonElement,
      actionId: 'filter',
      filterBox: filterBox as unknown as NonNullable<WorkbenchPageSearchRequest['filterBox']>,
    });
    const box1 = host.querySelector('imp-omnibox')!;
    const clear1 = box1.querySelector('[data-part="page-filters"]')?.children.find((c) => c.dataset['action'] === 'clear-page-filters');
    assert.ok(clear1, 'Clear chip rendered when filterBox is active');
    doc.activeElement = null;
    let prevented = false;
    let stopped = false;
    clear1.dispatch('click', {
      detail: 1,
      preventDefault: () => { prevented = true; },
      stopPropagation: () => { stopped = true; },
    });
    await Promise.resolve();
    assert.equal(prevented && stopped, true);
    assert.deepEqual(clearReasons, ['button']);
    assert.equal(active, false);
    assert.equal(ctrl.open.peek(), false);
    assert.equal(host.querySelector('imp-omnibox'), null);
    assert.deepEqual(box1.closeCalls, [false]);
    assert.equal(doc.activeElement, null, 'must not refocus search input after Clear');

    // Keyboard/virtual click (detail: 0) preserves restoreFocus=true even if clear mutates routeKey.
    active = true;
    mutateRoute = true;
    ctrl.openFor({
      trigger: trigger as unknown as HTMLButtonElement,
      actionId: 'filter',
      filterBox: filterBox as unknown as NonNullable<WorkbenchPageSearchRequest['filterBox']>,
    });
    const box2 = host.querySelector('imp-omnibox')!;
    const clear2 = box2.querySelector('[data-part="page-filters"]')?.children.find((c) => c.dataset['action'] === 'clear-page-filters');
    assert.ok(clear2);
    clear2.dispatch('click', { detail: 0 });
    assert.deepEqual(clearReasons, ['button', 'button']);
    assert.equal(ctrl.open.peek(), false);
    assert.equal(host.querySelector('imp-omnibox'), null);
    assert.deepEqual(box2.closeCalls, [true]);
    ac.abort();
  });

  it('9. createWorkbenchPageSearch observes filterBox, shows active query + shortcuts + Clear, and stays closed on tab return (task-220)', async () => {
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const shell = doc.createElement('div');
    const topbar = doc.createElement('div');
    topbar.rect = { left: 0, top: 0, right: 443, bottom: 48, width: 443, height: 48 };
    const trigger = doc.createElement('button');
    const viewRoot = doc.createElement('div');
    topbar.append(trigger);
    shell.append(topbar, viewRoot);
    host.append(shell);
    doc.body.append(host);

    const valSig = signal('status:attention');
    const scSig = signal([
      { id: 'unread', label: 'Unread', active: false, count: undefined as number | undefined },
      { id: 'working', label: 'Working', active: false, count: undefined as number | undefined },
    ]);
    let observed = 0;
    const calls: string[] = [];
    const filterBox = {
      open: false,
      hidden: true,
      disabled: false,
      get value() { return valSig.value; },
      get shortcuts() { return scSig.value; },
      get active() { return valSig.value.trim().length > 0 || scSig.value.some((s) => s.active); },
      observe(sig?: AbortSignal) {
        observed++;
        scSig.value = scSig.peek().map((s) => (s.id === 'unread' ? { ...s, count: 3 } : s));
        sig?.addEventListener('abort', () => { observed--; }, { once: true });
        return () => { observed--; };
      },
      setQuery(next: string) { calls.push(`setQuery:${next}`); valSig.value = next; return true; },
      toggleShortcut(id: string) {
        calls.push(`toggle:${id}`);
        scSig.value = scSig.peek().map((s) => (s.id === id ? { ...s, active: !s.active } : s));
        return true;
      },
      clear(reason: string) {
        calls.push(`clear:${reason}`);
        valSig.value = '';
        scSig.value = scSig.peek().map((s) => ({ ...s, active: false }));
        return true;
      },
    } as unknown as NonNullable<WorkbenchPageSearchRequest['filterBox']>;

    const routeKey = signal('chat');
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      host: host as unknown as HTMLElement,
      shell: shell as unknown as HTMLElement,
      topbar: topbar as unknown as HTMLElement,
      getViewRoot: () => viewRoot as unknown as HTMLElement,
      getViewMeta: () => ({ view: 'chat', label: 'Chat', placeholder: 'Search…', icon: 'message-circle' }),
      routeKey,
      signal: ac.signal,
    });

    // Open -> observes filterBox synchronously (live count 3), renders active query chip + shortcuts + Clear.
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'filter', filterBox });
    assert.equal(observed, 1);
    const box1 = host.querySelector('imp-omnibox')!;
    const strip1 = box1.querySelector('[data-part="page-filters"]')!;
    const qChip1 = box1.querySelector('[data-part="page-filter-query"]')!;
    assert.equal(qChip1.children[0]!.textContent, 'status:attention');
    assert.equal(qChip1.hasAttribute('data-active'), true);
    const unread1 = strip1.children.find((c) => c.dataset['shortcutId'] === 'unread')!;
    assert.equal(unread1.children[1]!.textContent, '3');
    assert.ok(strip1.children.some((c) => c.dataset['action'] === 'clear-page-filters'));

    // Tapping Unread toggles shortcut, dismisses overlay, and releases observer; tab round-trip stays closed.
    unread1.click();
    assert.equal(ctrl.open.peek(), false);
    assert.equal(observed, 0);
    assert.deepEqual(calls, ['toggle:unread']);
    routeKey.value = 'tasks';
    routeKey.value = 'chat';
    assert.equal(ctrl.open.peek(), false);
    assert.equal(host.querySelector('imp-omnibox'), null);
    assert.equal(filterBox.open, false);

    // Re-open -> shows active query + active Unread + Clear; query chip clears only query, Clear clears all.
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'filter', filterBox });
    const box2 = host.querySelector('imp-omnibox')!;
    const strip2 = box2.querySelector('[data-part="page-filters"]')!;
    const unread2 = strip2.children.find((c) => c.dataset['shortcutId'] === 'unread')!;
    assert.equal(unread2.getAttribute('aria-pressed'), 'true');
    assert.equal(unread2.hasAttribute('data-active'), true);
    box2.querySelector('[data-part="page-filter-query"]')!.click();
    await Promise.resolve();
    assert.equal(box2.querySelector('[data-part="page-filter-query"]'), null);
    assert.equal(unread2.getAttribute('aria-pressed'), 'true', 'query chip preserves active shortcut');
    assert.equal(doc.activeElement, box2.inputElement);
    const clear2 = strip2.children.find((c) => c.dataset['action'] === 'clear-page-filters')!;
    doc.activeElement = null;
    clear2.click();
    await Promise.resolve();
    assert.equal(filterBox.active, false);
    assert.equal(scSig.peek().find((s) => s.id === 'unread')?.active, false);
    assert.equal(ctrl.open.peek(), false);
    assert.equal(host.querySelector('imp-omnibox'), null);
    assert.deepEqual(box2.closeCalls, [false]);
    assert.equal(doc.activeElement, null, 'Clear dismisses without refocusing search input');
    assert.equal(observed, 0);
    assert.deepEqual(calls, ['toggle:unread', 'setQuery:', 'clear:button']);
    ac.abort();
    assert.equal(observed, 0);
  });

  it('10. createWorkbenchPageSearch surfaces # tag completions, binds resolveTarget, applies filter (tap & Mod+Enter), and clears+dismisses (task-222)', async () => {
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const shell = doc.createElement('div');
    const topbar = doc.createElement('div');
    topbar.rect = { left: 0, top: 0, right: 1440, bottom: 48, width: 1440, height: 48 };
    const trigger = doc.createElement('button');
    const viewRoot = doc.createElement('div');
    const threadRoot = doc.createElement('div');
    const targetRow = doc.createElement('article');
    viewRoot.append(targetRow);
    topbar.append(trigger);
    shell.append(topbar, viewRoot, threadRoot);
    host.append(shell);
    doc.body.append(host);

    const activeFilter = signal('');
    const filterActive = signal(false);
    const applied: string[] = [];
    let cleared = 0;
    helpers.registerPageSearch(viewRoot as unknown as Element, {
      id: 'test.chat',
      label: 'Search Chat',
      filterActive,
      getTags: () => [
        { tag: 'unread', description: 'Unread', icon: 'inbox', alwaysShow: true },
        { tag: 'working', description: 'Working', icon: 'bot', alwaysShow: true },
      ],
      getFilter: () => activeFilter.peek(),
      applyFilter: (q) => { applied.push(q); activeFilter.value = q; filterActive.value = Boolean(q); },
      clearFilter: () => { cleared++; activeFilter.value = ''; filterActive.value = false; },
      getItems: () => [
        { id: 'm1', label: 'Fix layout', tags: ['unread', 'ui'], resolveTarget: () => targetRow as unknown as HTMLElement },
        { id: 'm2', label: 'Note about unread', tags: ['bug'] },
      ],
    });
    helpers.registerPageSearch(threadRoot as unknown as Element, {
      id: 'test.thread',
      label: 'Search Thread',
      getTags: () => [{ tag: 'root', description: 'Root', alwaysShow: true }],
      getItems: () => [{ id: 't1', label: 'Reply one', tags: ['root', 'thread-only'] }],
    });

    const routeKey = signal('chat');
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      host: host as unknown as HTMLElement,
      shell: shell as unknown as HTMLElement,
      topbar: topbar as unknown as HTMLElement,
      getViewRoot: () => viewRoot as unknown as HTMLElement,
      getViewMeta: () => ({ view: 'chat', label: 'Chat', placeholder: 'Search…', icon: 'message-circle' }),
      routeKey,
      signal: ac.signal,
    });

    ctrl.openFor({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'filter' });
    const box = host.querySelector('imp-omnibox')! as FakeEl & { value?: string };
    const prov = box.providers[0] as {
      query: (ctx?: { rawQuery?: string; caret?: number; query?: string }) => Array<{
        id: string; badge?: string; tagToken?: string; onSelect?: () => Promise<void>;
      }>;
    };

    // `#` surfaces only active-page tags (zero thread-only leak) with live counts.
    const hashRows = prov.query({ rawQuery: '#', caret: 1, query: '#' });
    const tagIds = hashRows.filter((r) => r.tagToken).map((r) => `${r.id}=${r.badge}`);
    assert.deepEqual(tagIds, ['tag:unread=1', 'tag:bug=1', 'tag:ui=1', 'tag:working=0']);
    assert.equal(tagIds.some((s) => s.includes('thread-only')), false);
    assert.equal(box.querySelector('[data-part="apply-filter"]')?.hidden ?? true, true, 'bare # hides apply button');

    // renderOmniboxOptionRow tags completion rows with data-tag-option and data-tag.
    const optRow = doc.createElement('div');
    helpers.renderOmniboxOptionRow(doc as unknown as Document, optRow as unknown as HTMLDivElement, {
      uid: 2, index: 0, active: false,
      item: { id: 'tag:unread', label: '#unread', description: 'Unread', badge: '1', tagToken: 'unread' },
      spans: [], isOneWay: false,
    });
    assert.equal(optRow.hasAttribute('data-tag-option'), true);
    assert.equal(optRow.dataset['tag'], 'unread');

    // resolveTarget binds to revealPageSearchTarget (focus + highlight).
    await hashRows.find((r) => r.id === 'm1')!.onSelect!();
    assert.equal(targetRow.hasAttribute(wb.PAGE_SEARCH_HIGHLIGHT_ATTR), true);
    assert.equal(doc.activeElement, targetRow);

    // Typing `#unread #ui` exposes apply-filter footer with live count and applies on click.
    box.value = '#unread #ui ';
    box.dispatch('imp-input', { detail: { value: box.value } });
    const applyBtn = box.querySelector('[data-part="apply-filter"]')!;
    assert.equal(applyBtn.hidden, false);
    assert.equal(applyBtn.dataset['query'], '#unread #ui');
    assert.equal(applyBtn.children[2]!.textContent, '1');
    applyBtn.click();
    assert.deepEqual(applied, ['#unread #ui']);
    assert.equal(ctrl.open.peek(), false);

    // Reopening shows active query chip + Clear chip; tapping Clear clears filter and dismisses.
    ctrl.openFor({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'filter' });
    const box2 = host.querySelector('imp-omnibox')! as FakeEl & { value?: string };
    const filters = box2.querySelector('[data-part="page-filters"]')!;
    const qChip = filters.children.find((c) => c.dataset['action'] === 'clear-page-query')!;
    const clrChip = filters.children.find((c) => c.dataset['action'] === 'clear-page-filters')!;
    assert.equal(qChip.children[0]!.textContent, '#unread #ui');
    clrChip.click();
    assert.equal(cleared, 1);
    assert.equal(activeFilter.peek(), '');
    assert.equal(ctrl.open.peek(), false);

    // Mod+Enter (`imp-action` id=`apply-filter`) applies and restores focus.
    ctrl.openFor({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'filter' });
    const box3 = host.querySelector('imp-omnibox')! as FakeEl & { value?: string };
    box3.value = '#unread layout';
    box3.dispatch('imp-action', { detail: { id: 'apply-filter', value: box3.value } });
    assert.deepEqual(applied, ['#unread #ui', '#unread layout']);
    assert.deepEqual(box3.closeCalls, [true]);

    // scopeRoot isolates thread page-search tags from chat.
    ctrl.openFor({ scopeRoot: threadRoot as unknown as HTMLElement, actionId: 'search-thread' });
    const tBox = host.querySelector('imp-omnibox')!;
    const tProv = tBox.providers[0] as typeof prov;
    const tTags = tProv.query({ rawQuery: '#', caret: 1 }).filter((r) => r.tagToken).map((r) => r.tagToken);
    assert.deepEqual(tTags, ['root', 'thread-only']);

    // Settings exposes #modified and #section:<id> tags and filters by them.
    const secs: SettingsSnapshot['sections'] = [{
      id: 'ui.look', category: 'appearance', title: 'Appearance', order: 1,
      fields: [
        makeField({ path: 'ui.theme', key: 'theme', title: 'Theme', modified: true }),
        makeField({ path: 'ui.density', key: 'density', title: 'Density', modified: false }),
      ],
    }];
    const sItems = wb.buildSettingsSearchItems({
      file: { path: 'c.toml', exists: true, writable: true, baseHash: 'h', overrideCount: 1 },
      pendingRestartKeys: [], allowRestart: true, unmodeledSections: [], sections: secs,
    });
    assert.deepEqual(sItems[0]!.tags, ['modified', 'appearance', 'section:ui.look']);
    assert.deepEqual(sItems[1]!.tags, ['appearance', 'section:ui.look']);
    const sFiltered = wb.filterSettingsSections(secs, '#modified theme', false);
    assert.deepEqual(sFiltered.flatMap((s) => s.fields.map((f) => f.path)), ['ui.theme']);
    assert.deepEqual(wb.filterSettingsSections(secs, '#modified density', false), []);
    ac.abort();
  });
});
