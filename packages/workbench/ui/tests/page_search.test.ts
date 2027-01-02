// Unit regression tests for page-scoped search (`<imp-omnibox>` `?` trigger,
// `registerPageSearch`, `buildSettingsSearchItems`, `stripSearchViewActions`,
// `expandAncestorDisclosures`, `revealPageSearchTarget`, and `createWorkbenchPageSearch` — task-200, task-306).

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

const [reactive, helpers, wbIndex, wbOmnibox, settingsMod] = await Promise.all([
  import('@imp/core/reactive'),
  import('@imp/components/omnibox_helpers'),
  import('../index.ts'),
  import('../omnibox.ts'),
  import('../settings.ts'),
]);
const wb = { ...wbIndex, ...wbOmnibox };
const { signal } = reactive;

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
  value = '';
  private _providers: unknown[] = [];
  get providers(): unknown[] { return this._providers; }
  set providers(v: unknown[]) {
    this._providers = v;
    if (this.open && this.value.startsWith('?') && !this.value.includes('\n')) {
      this.runPageQuery();
    }
  }
  inputElement: FakeEl | null = null;
  closeCalls: boolean[] = [];
  openCalls = 0;
  toggleFn?: (force?: boolean) => boolean;
  onClickFn?: () => void;
  runPageQuery(caret?: number): Array<Record<string, unknown>> {
    const prov = this._providers.find((p) => Boolean((p as { pageSearch?: boolean })?.pageSearch)) as
      | { query: (ctx: { trigger: '?'; query: string; rawQuery: string; caret: number; rangeOffset: number; target: null; signal: AbortSignal }) => Array<Record<string, unknown>> }
      | undefined;
    if (!prov) return [];
    const raw = this.value.startsWith('?') ? this.value.slice(1) : '';
    const c = caret ?? raw.length;
    return prov.query({ trigger: '?', query: raw.trimStart(), rawQuery: raw, caret: c, rangeOffset: 1, target: null, signal: new AbortController().signal });
  }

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
      if (s === '[hidden]' && this.hidden) return true;
      if (s === '[data-filter-key]' && this.hasAttribute('data-filter-key')) return true;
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
  blur(): void { if (this.ownerDocument.activeElement === this) this.ownerDocument.activeElement = null; }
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
  private _preCmd = '';
  openBrowse(trig = '?', query?: string): void {
    this.openAndFocus();
    if (!this.value.startsWith('?') && !this.value.startsWith('/')) this._preCmd = this.value;
    this.value = `${trig}${query ?? ''}`;
    if (trig === '?') {
      this.setAttribute('data-page-search', '');
      this.runPageQuery();
    }
    this.dispatch('imp-input', { detail: { value: this.value } });
  }
  closeModal(restoreFocus = true): void {
    this.closeCalls.push(restoreFocus);
    if (this.value.startsWith('?')) {
      this.value = this._preCmd;
      this._preCmd = '';
    }
    if (!this.open && !this.hasAttribute('data-page-search')) return;
    this.open = false;
    this.removeAttribute('data-page-search');
    this.dispatch('imp-close', { detail: { restoreFocus } });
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
    assert.equal(helpers.resolveOmniboxEmptyText(0, false, true), 'No matches — try ?, >, #, /, or @');
    assert.equal(helpers.resolveOmniboxEmptyText(0, false, true, undefined, '>'), 'No matching destinations — Esc to quote');
    assert.equal(helpers.resolveOmniboxEmptyText(0, false, true, undefined, '#'), 'No matching tags — Esc to keep text');
    assert.equal(helpers.resolveOmniboxEmptyText(0, false, false, undefined, '#'), 'No tags for this view — Esc to keep text');
    assert.equal(helpers.omniboxDedupKey({ label: '/api/v1' }, '?', true), '');
    assert.equal(helpers.omniboxDedupKey({ label: '/theme' }, '?', false), 'slash:/theme');
    assert.equal(helpers.omniboxDedupKey({ label: '#unread', tagToken: 'unread' }, '#', false), 'tag:unread');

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
    const items = settingsMod.buildSettingsSearchItems(snap, {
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
    const secOnly = settingsMod.buildSettingsSearchItems(snap, { section: 'ui.look', modifiedOnly: true });
    assert.deepEqual(secOnly.map((i) => i.id), ['setting:ui.theme']);
  });

  it('4. stripSearchViewActions removes icon="search" topbar actions, preserves non-search actions, and drops legacy overlay exports', () => {
    const doc = new FakeDoc();
    const btn = doc.createElement('button') as unknown as HTMLButtonElement;
    const origCalls: string[] = [];
    const wbRec = wb as unknown as Record<string, unknown>;
    assert.equal(wbRec['bindPageSearchViewActions'], undefined, 'legacy bindPageSearchViewActions removed');
    assert.equal(wbRec['PAGE_SEARCH_OMNIBOX_ID'], undefined, 'legacy PAGE_SEARCH_OMNIBOX_ID removed');

    const filterOnly: TopbarViewAction[] = [
      { id: 'filter', icon: 'filter', ariaLabel: 'Filter messages', onActivate: () => origCalls.push('funnel') },
      { id: 'add', icon: 'plus', ariaLabel: 'Add', onActivate: () => origCalls.push('add') },
    ];
    assert.equal(wb.stripSearchViewActions(filterOnly), filterOnly, 'non-search actions returned untouched');
    assert.deepEqual(wb.stripSearchViewActions([]), []);
    wb.stripSearchViewActions(filterOnly)[0]!.onActivate(btn);
    assert.deepEqual(origCalls, ['funnel']);

    const mixed: TopbarViewAction[] = [
      { id: 'search', icon: 'search', ariaLabel: 'Search tasks', onActivate: () => origCalls.push('search') },
      { id: 'add', icon: 'plus', ariaLabel: 'Add', onActivate: () => origCalls.push('add') },
      { id: 'toml', icon: 'file', ariaLabel: 'View TOML', onActivate: () => origCalls.push('toml') },
    ];
    const stripped = wb.stripSearchViewActions(mixed);
    assert.deepEqual(stripped.map((a) => a.id), ['add', 'toml']);
    assert.equal(stripped[0], mixed[1]);
    assert.equal(stripped[1], mixed[2]);
    assert.equal(Object.isFrozen(stripped), true);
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

  const makeDockOmnibox = (doc: FakeDoc, parent: FakeEl) => {
    const wrap = doc.createElement('div');
    wrap.className = 'imp-wb-omnibox';
    const box = doc.createElement('imp-omnibox');
    box.id = 'workbench-omnibox';
    box.mode = 'dock';
    box.placeholder = 'Message · ? · > · # · / · @';
    box.setAttribute('aria-label', 'Omnibox');
    wrap.append(box);
    parent.append(wrap);
    return { wrap, box };
  };

  it('6. createWorkbenchPageSearch reuses docked omnibox, refreshes reactively, honors [data-imp-preserve-overlays], and closes on outside/re-tap/route', async () => {
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const shell = doc.createElement('div');
    const topbar = doc.createElement('div');
    const trigger = doc.createElement('button');
    const feedback = doc.createElement('button');
    feedback.setAttribute('data-imp-preserve-overlays', '');
    const viewRoot = doc.createElement('div');
    topbar.append(trigger, feedback);
    shell.append(topbar, viewRoot);
    const { wrap, box } = makeDockOmnibox(doc, shell);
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
      omnibox: box as never,
      shell: shell as unknown as HTMLElement,
      filterBarHost: wrap as unknown as HTMLElement,
      getViewRoot: () => viewRoot as unknown as HTMLElement,
      getViewMeta: () => ({ view: 'settings', label: 'Settings', placeholder: 'Search…', icon: 'settings' }),
      routeKey,
      signal: ac.signal,
    });

    assert.equal(ctrl.open.peek(), false);
    assert.equal(ctrl.provider.pageSearch, true);
    assert.equal(host.querySelectorAll('imp-omnibox').length, 1, 'single docked omnibox');
    assert.equal(wrap.querySelector('[data-part="active-filters"]'), null, 'no active-filter strip while inactive');

    // Preserves pre-command draft, mounts zero second omnibox or scrim, and applies page chrome.
    box.value = 'draft message';
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'search' });
    assert.equal(ctrl.open.peek(), true);
    assert.equal(host.querySelectorAll('imp-omnibox').length, 1, 'no duplicate overlay omnibox');
    assert.equal(host.children.some((c) => c.hasAttribute('data-imp-scrim')), false, 'no legacy scrim');
    assert.equal(box.mode, 'dock');
    assert.equal(box.value, '?');
    assert.equal(box.dataset['searchView'], 'settings');
    assert.equal(box.getAttribute('aria-label'), 'Search Settings');
    assert.equal(box.placeholder, 'Search settings…');

    // [data-imp-preserve-overlays] keeps page search open.
    doc.dispatch('pointerdown', feedback);
    assert.equal(ctrl.open.peek(), true);

    // Reactive source.version update refreshes provider items in place.
    items = [{ id: 'a', label: 'Alpha' }, { id: 'b', label: 'Beta' }];
    ver.value = 1;
    await Promise.resolve();
    assert.deepEqual(box.runPageQuery().map((i) => i['id']), ['a', 'b']);

    // Re-tapping trigger: pointerdown closes, restores draft/chrome/focus, trailing click toggle does not reopen.
    doc.dispatch('pointerdown', trigger);
    assert.equal(ctrl.open.peek(), false);
    assert.equal(box.value, 'draft message');
    assert.equal(box.dataset['searchView'], undefined);
    assert.equal(box.getAttribute('aria-label'), 'Omnibox');
    assert.equal(box.placeholder, 'Message · ? · > · # · / · @');
    assert.equal(doc.activeElement, trigger);
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'search' });
    assert.equal(ctrl.open.peek(), false, 'trailing click suppressed');

    // Typing '?' starts a session lazily via provider.query; outside pointerdown closes and blurs.
    box.openBrowse('?', '');
    assert.equal(ctrl.open.peek(), true);
    doc.dispatch('pointerdown', doc.body);
    assert.equal(ctrl.open.peek(), false);
    assert.equal(doc.activeElement, null);

    // Route change closes without restoring focus.
    box.closeCalls.length = 0;
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'search' });
    routeKey.value = 'agents';
    assert.equal(ctrl.open.peek(), false);
    assert.deepEqual(box.closeCalls, [false]);
    ac.abort();
  });

  it('7. scopes split detail search via resolvePageSearchScope, split scope chips & registerPageSearchHost, syncs ARIA, and expands matching disclosures', async () => {
    // resolvePageSearchScope targets open non-hidden split detail when stacked (< stackBelowPx), focused, or omnibox-targeted.
    const chatPage = wb.normalizeWorkbenchPageInput({
      id: 'chat',
      plugin: 'swarm',
      title: 'Chat',
      icon: 'message-circle',
      layout: 'split',
      widget: 'swarm.feed',
      detailWidget: 'swarm.thread',
      detailParam: 'thread',
      params: ['channel', 'thread', 'q'],
      split: { stackBelowPx: 768, drawerBelowPx: 1120 },
    })!;
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: '' }, viewportWidth: 443 }), 'page');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: '' }, viewportWidth: 1440, detailTargeted: true }), 'page');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: 't1' }, viewportWidth: 375 }), 'detail');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: 't1' }, viewportWidth: 443 }), 'detail');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: 't1' }, viewportWidth: 767 }), 'detail');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: 't1' }, viewportWidth: 443, detailHidden: true }), 'page');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: 't1' }, viewportWidth: 1440, detailHidden: true, detailTargeted: true }), 'page');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: 't1' }, viewportWidth: 768 }), 'page');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: 't1' }, viewportWidth: 1440 }), 'page');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: 't1' }, viewportWidth: 1440, detailTargeted: true }), 'detail');
    assert.equal(wb.resolvePageSearchScope({ page: chatPage, params: { view: 'chat', thread: 't1' }, viewportWidth: 1440, detailFocused: true }), 'detail');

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

    const { wrap, box } = makeDockOmnibox(doc, shell);
    const threadMeta = { view: 'thread', label: 'Thread', placeholder: 'Search this thread\u2026', icon: 'message-circle' };
    const chatMeta = { view: 'chat', label: 'Chat', placeholder: 'Search messages\u2026', icon: 'message-circle' };
    let showSplit = false;
    const routeKey = signal('chat\0main\0t1\0d');
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      omnibox: box as never,
      shell: shell as unknown as HTMLElement,
      filterBarHost: wrap as unknown as HTMLElement,
      getViewRoot: () => feedPane as unknown as HTMLElement,
      getViewMeta: () => chatMeta,
      getScopes: () => (showSplit
        ? [
            { id: 'thread', label: 'Thread', root: threadPane as unknown as HTMLElement, meta: threadMeta, actionId: 'search-thread', filterBox: null },
            { id: 'chat', label: 'Chat', root: feedPane as unknown as HTMLElement, meta: chatMeta, actionId: 'filter' },
          ]
        : [{ id: 'thread', label: 'Thread', root: threadPane as unknown as HTMLElement, meta: threadMeta, actionId: 'search-thread', filterBox: null }]),
      routeKey,
      signal: ac.signal,
    });
    helpers.registerPageSearchHost(shell as unknown as Element, (req) => {
      ctrl.toggle({
        trigger: req.trigger ?? null,
        actionId: req.actionId ?? 'search-thread',
        scopeId: 'thread',
        filterBox: null,
        scopeRoot: req.scopeRoot,
        meta: threadMeta,
        syncTriggerAria: true,
      });
    }, ac.signal);

    assert.equal(helpers.hasPageSearchHost(threadTrigger as unknown as Element), true);
    assert.equal(helpers.requestPageSearch({
      scopeRoot: threadPane as unknown as HTMLElement,
      trigger: threadTrigger as unknown as HTMLElement,
      actionId: 'search-thread',
    }), true);

    assert.equal(box.dataset['searchView'], 'thread');
    assert.equal(box.placeholder, 'Search this thread\u2026');
    assert.equal(box.dataset['emptyText'], 'No matches in this thread');
    assert.equal(box.querySelector('[data-part="page-filters"]'), null, 'single mobile thread scope omits scope/filter chips');
    assert.equal(threadTrigger.getAttribute('aria-expanded'), 'true');
    assert.equal(threadTrigger.getAttribute('aria-controls'), 'workbench-omnibox');

    // Live thread reply updates provider without leaking feed items.
    threadItems = [{ id: 'thread:r2', label: 'Live reply' }, ...threadItems];
    threadVer.value = 1;
    await Promise.resolve();
    box.value = '?indigo-needle';
    const rows = box.runPageQuery() as Array<{ id: string; onSelect?: () => Promise<void> | void }>;
    assert.deepEqual(rows.map((r) => r.id), ['thread:r2', 'thread:r1']);

    // Selecting after close invokes async resolveTarget, expands only matching non-secret <details>, focuses & highlights.
    ctrl.close(false);
    assert.equal(threadTrigger.getAttribute('aria-expanded'), 'false');
    assert.equal(threadTrigger.getAttribute('aria-controls'), null);
    assert.equal(box.dataset['emptyText'], undefined);
    await rows[1]!.onSelect!();
    assert.equal(matchDetails.open, true);
    assert.equal(otherDetails.open, false);
    assert.equal(secretDetails.open, false);
    assert.equal(replyEl.hasAttribute(wb.PAGE_SEARCH_HIGHLIGHT_ATTR), true);
    assert.equal(doc.activeElement, replyEl);

    // Visible split exposes [Thread] / [Chat] scope chips and keeps scopes strictly separate.
    showSplit = true;
    helpers.requestPageSearch({
      scopeRoot: threadPane as unknown as HTMLElement,
      trigger: threadTrigger as unknown as HTMLElement,
      actionId: 'search-thread',
    });
    const scopeChips = box.querySelectorAll('[data-part="page-search-scope"]');
    assert.deepEqual(scopeChips.map((c) => `${c.dataset['scopeId']}:${c.getAttribute('aria-pressed')}`), ['thread:true', 'chat:false']);
    scopeChips[1]!.click();
    assert.equal(box.dataset['searchView'], 'chat');
    assert.deepEqual(scopeChips.map((c) => `${c.dataset['scopeId']}:${c.getAttribute('aria-pressed')}`), ['thread:false', 'chat:true']);
    assert.deepEqual(box.runPageQuery().map((r) => r['label']), ['MainOnlyMessage', 'report.pdf']);

    // Toggling back to feed via external trigger also closes and clears threadTrigger ARIA.
    ctrl.toggle({ trigger: feedTrigger as unknown as HTMLButtonElement, actionId: 'filter' });
    assert.equal(ctrl.open.peek(), false);
    assert.equal(threadTrigger.getAttribute('aria-expanded'), 'false');
    ctrl.toggle({ trigger: feedTrigger as unknown as HTMLButtonElement, actionId: 'filter' });
    assert.equal(box.dataset['searchView'], 'chat');

    // Switching or closing thread dismisses page search; abort unregisters host.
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
    const { wrap, box } = makeDockOmnibox(doc, shell);
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      omnibox: box as never,
      shell: shell as unknown as HTMLElement,
      filterBarHost: wrap as unknown as HTMLElement,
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
    const clear1 = box.querySelector('[data-part="page-filters"]')?.children.find((c) => c.dataset['action'] === 'clear-page-filters');
    assert.ok(clear1, 'Clear chip rendered when filterBox is active');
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
    assert.equal(box.querySelector('[data-part="page-filters"]'), null);
    assert.deepEqual(box.closeCalls, [false]);
    assert.equal(doc.activeElement, null, 'must blur and not refocus search input after pointer Clear');

    // Keyboard/virtual click (detail: 0) preserves restoreFocus=true even if clear mutates routeKey.
    active = true;
    mutateRoute = true;
    box.closeCalls.length = 0;
    ctrl.openFor({
      trigger: trigger as unknown as HTMLButtonElement,
      actionId: 'filter',
      filterBox: filterBox as unknown as NonNullable<WorkbenchPageSearchRequest['filterBox']>,
    });
    const clear2 = box.querySelector('[data-part="page-filters"]')?.children.find((c) => c.dataset['action'] === 'clear-page-filters');
    assert.ok(clear2);
    clear2.dispatch('click', { detail: 0 });
    assert.deepEqual(clearReasons, ['button', 'button']);
    assert.equal(ctrl.open.peek(), false);
    assert.equal(box.querySelector('[data-part="page-filters"]'), null);
    assert.deepEqual(box.closeCalls, [true]);
    assert.equal(doc.activeElement, trigger);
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

    const { wrap, box } = makeDockOmnibox(doc, shell);
    const routeKey = signal('chat');
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      omnibox: box as never,
      shell: shell as unknown as HTMLElement,
      filterBarHost: wrap as unknown as HTMLElement,
      getViewRoot: () => viewRoot as unknown as HTMLElement,
      getViewMeta: () => ({ view: 'chat', label: 'Chat', placeholder: 'Search…', icon: 'message-circle' }),
      getScopes: () => [{
        id: 'chat',
        label: 'Chat',
        root: viewRoot as unknown as HTMLElement,
        meta: { view: 'chat', label: 'Chat', placeholder: 'Search…', icon: 'message-circle' },
        filterBox,
      }],
      routeKey,
      signal: ac.signal,
    });

    // Active-filter strip mounts before omnibox with one-tap edit + clear pill reflecting active query.
    const activeStrip = wrap.querySelector('[data-part="active-filters"]')!;
    assert.ok(activeStrip && !activeStrip.hidden);
    assert.equal(wrap.children[0], activeStrip);
    const pill = activeStrip.querySelector('[data-part="active-filter"]')!;
    assert.equal(pill.children[0]!.children[1]!.textContent, 'status:attention');

    // Open -> observes filterBox synchronously (live count 3), renders active query chip + shortcuts + Clear.
    ctrl.toggle({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'filter', filterBox });
    assert.equal(observed, 1);
    const strip1 = box.querySelector('[data-part="page-filters"]')!;
    const qChip1 = box.querySelector('[data-part="page-filter-query"]')!;
    assert.equal(qChip1.children[0]!.textContent, 'status:attention');
    assert.equal(qChip1.hasAttribute('data-active'), true);
    const unread1 = strip1.children.find((c) => c.dataset['shortcutId'] === 'unread')!;
    assert.equal(unread1.children[1]!.textContent, '3');
    assert.ok(strip1.children.some((c) => c.dataset['action'] === 'clear-page-filters'));

    // Tapping Unread toggles shortcut, dismisses popup, updates active-filter pill, and releases observer.
    unread1.click();
    assert.equal(ctrl.open.peek(), false);
    assert.equal(observed, 0);
    assert.deepEqual(calls, ['toggle:unread']);
    assert.equal(pill.children[0]!.children[1]!.textContent, 'status:attention \u00b7 Unread');
    routeKey.value = 'tasks';
    routeKey.value = 'chat';
    assert.equal(ctrl.open.peek(), false);
    assert.equal(box.hasAttribute('data-page-search'), false);
    assert.equal(filterBox.open, false);

    // Re-open via active-filter edit pill -> shows active query + active Unread + Clear; query chip clears only query, Clear clears all.
    box.closeCalls.length = 0;
    pill.children[0]!.click();
    assert.equal(ctrl.open.peek(), true);
    const strip2 = box.querySelector('[data-part="page-filters"]')!;
    const unread2 = strip2.children.find((c) => c.dataset['shortcutId'] === 'unread')!;
    assert.equal(unread2.getAttribute('aria-pressed'), 'true');
    assert.equal(unread2.hasAttribute('data-active'), true);
    box.querySelector('[data-part="page-filter-query"]')!.click();
    await Promise.resolve();
    assert.equal(box.querySelector('[data-part="page-filter-query"]'), null);
    assert.equal(unread2.getAttribute('aria-pressed'), 'true', 'query chip preserves active shortcut');
    assert.equal(pill.children[0]!.children[1]!.textContent, 'Unread');
    assert.equal(doc.activeElement, box.inputElement);
    const clear2 = strip2.children.find((c) => c.dataset['action'] === 'clear-page-filters')!;
    clear2.click();
    await Promise.resolve();
    assert.equal(filterBox.active, false);
    assert.equal(activeStrip.hidden, true, 'active-filter strip hides at 0px once cleared');
    assert.equal(scSig.peek().find((s) => s.id === 'unread')?.active, false);
    assert.equal(ctrl.open.peek(), false);
    assert.equal(box.querySelector('[data-part="page-filters"]'), null);
    assert.deepEqual(box.closeCalls, [false]);
    assert.equal(doc.activeElement, null, 'Clear dismisses without refocusing search input');
    assert.equal(observed, 0);
    assert.deepEqual(calls, ['toggle:unread', 'setQuery:', 'clear:button']);

    // One-tap clear directly on the active-filter pill clears without opening omnibox ?.
    valSig.value = 'Zephyr';
    assert.equal(activeStrip.hidden, false);
    const pill2 = activeStrip.querySelector('[data-part="active-filter"]')!;
    pill2.children[1]!.click();
    assert.equal(filterBox.active, false);
    assert.equal(activeStrip.hidden, true);
    assert.equal(ctrl.open.peek(), false);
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

    const { wrap, box } = makeDockOmnibox(doc, shell);
    const routeKey = signal('chat');
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      omnibox: box as never,
      shell: shell as unknown as HTMLElement,
      filterBarHost: wrap as unknown as HTMLElement,
      getViewRoot: () => viewRoot as unknown as HTMLElement,
      getViewMeta: () => ({ view: 'chat', label: 'Chat', placeholder: 'Search…', icon: 'message-circle' }),
      routeKey,
      signal: ac.signal,
    });

    ctrl.openFor({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'filter' });

    // `?#` surfaces only active-page tags (zero thread-only leak) with live counts and offset replaceRange.
    box.value = '?#';
    const hashRows = box.runPageQuery(1) as Array<{
      id: string; badge?: string; tagToken?: string; replaceRange?: readonly [number, number]; onSelect?: () => Promise<void>;
    }>;
    const tagIds = hashRows.filter((r) => r.tagToken).map((r) => `${r.id}=${r.badge}`);
    assert.deepEqual(tagIds, ['tag:unread=1', 'tag:bug=1', 'tag:ui=1', 'tag:working=0']);
    assert.deepEqual(hashRows.find((r) => r.id === 'tag:unread')?.replaceRange, [1, 2], 'replaceRange preserves leading ?');
    assert.equal(tagIds.some((s) => s.includes('thread-only')), false);
    assert.equal(box.querySelector('[data-part="apply-filter"]')?.hidden ?? true, true, 'bare # hides apply button');

    // renderOmniboxOptionRow tags completion rows with data-tag-option, data-tag, and data-page-item.
    const optRow = doc.createElement('div');
    helpers.renderOmniboxOptionRow(doc as unknown as Document, optRow as unknown as HTMLDivElement, {
      uid: 2, index: 0, active: false, page: true,
      item: { id: 'tag:unread', label: '#unread', description: 'Unread', badge: '1', tagToken: 'unread' },
      spans: [], isOneWay: false,
    });
    assert.equal(optRow.hasAttribute('data-tag-option'), true);
    assert.equal(optRow.hasAttribute('data-page-item'), true);
    assert.equal(optRow.dataset['tag'], 'unread');

    // resolveTarget binds to revealPageSearchTarget (focus + highlight).
    await hashRows.find((r) => r.id === 'm1')!.onSelect!();
    assert.equal(targetRow.hasAttribute(wb.PAGE_SEARCH_HIGHLIGHT_ATTR), true);
    assert.equal(doc.activeElement, targetRow);

    // Typing `?#unread #ui ` exposes apply-filter footer with live count and applies on click (clearing ?query).
    box.value = '?#unread #ui ';
    box.dispatch('imp-input', { detail: { value: box.value } });
    const applyBtn = box.querySelector('[data-part="apply-filter"]')!;
    assert.equal(applyBtn.hidden, false);
    assert.equal(applyBtn.dataset['query'], '#unread #ui');
    assert.equal(applyBtn.children[2]!.textContent, '1');
    applyBtn.click();
    assert.deepEqual(applied, ['#unread #ui']);
    assert.equal(ctrl.open.peek(), false);
    assert.equal(box.value, '');

    // Reopening shows active query chip + Clear chip; tapping Clear clears filter and dismisses.
    ctrl.openFor({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'filter' });
    const filters = box.querySelector('[data-part="page-filters"]')!;
    const qChip = filters.children.find((c) => c.dataset['action'] === 'clear-page-query')!;
    const clrChip = filters.children.find((c) => c.dataset['action'] === 'clear-page-filters')!;
    assert.equal(qChip.children[0]!.textContent, '#unread #ui');
    clrChip.click();
    assert.equal(cleared, 1);
    assert.equal(activeFilter.peek(), '');
    assert.equal(ctrl.open.peek(), false);

    // Mod+Enter (`imp-action` id=`apply-filter`) applies and restores focus.
    box.closeCalls.length = 0;
    ctrl.openFor({ trigger: trigger as unknown as HTMLButtonElement, actionId: 'filter' });
    box.value = '?#unread layout';
    box.dispatch('imp-action', { detail: { id: 'apply-filter', value: '#unread layout' } });
    assert.deepEqual(applied, ['#unread #ui', '#unread layout']);
    assert.deepEqual(box.closeCalls, [true]);

    // scopeRoot isolates thread page-search tags from chat.
    ctrl.openFor({ scopeRoot: threadRoot as unknown as HTMLElement, actionId: 'search-thread' });
    box.value = '?#';
    const tTags = box.runPageQuery(1).filter((r) => r['tagToken']).map((r) => r['tagToken']);
    assert.deepEqual(tTags, ['root', 'thread-only']);

    // Settings exposes #modified and #section:<id> tags and filters by them.
    const secs: SettingsSnapshot['sections'] = [{
      id: 'ui.look', category: 'appearance', title: 'Appearance', order: 1,
      fields: [
        makeField({ path: 'ui.theme', key: 'theme', title: 'Theme', modified: true }),
        makeField({ path: 'ui.density', key: 'density', title: 'Density', modified: false }),
      ],
    }];
    const sItems = settingsMod.buildSettingsSearchItems({
      file: { path: 'c.toml', exists: true, writable: true, baseHash: 'h', overrideCount: 1 },
      pendingRestartKeys: [], allowRestart: true, unmodeledSections: [], sections: secs,
    });
    assert.deepEqual(sItems[0]!.tags, ['modified', 'appearance', 'section:ui.look']);
    assert.deepEqual(sItems[1]!.tags, ['appearance', 'section:ui.look']);
    const sFiltered = settingsMod.filterSettingsSections(secs, '#modified theme', false);
    assert.deepEqual(sFiltered.flatMap((s) => s.fields.map((f) => f.path)), ['ui.theme']);
    assert.deepEqual(settingsMod.filterSettingsSections(secs, '#modified density', false), []);
    ac.abort();
  });

  it('11. workbench.omnibox.tags scopes # tags, excludes channels, ranks active/declared first, toggles/stacks filters & switches split scopes (task-317)', async () => {
    assert.equal(helpers.isLeadingTagQuery('#'), true);
    assert.equal(helpers.isLeadingTagQuery('#waiting:me'), true);
    assert.equal(helpers.isLeadingTagQuery('#area:ui'), true);
    for (const bad of ['', '# ', '# Heading', '##', '## Sub', '#foo bar', 'a#b', 'https://x#y', 'line1\n#foo', '#foo\nbar']) {
      assert.equal(helpers.isLeadingTagQuery(bad), false, `not a leading tag query: ${JSON.stringify(bad)}`);
    }
    assert.equal(helpers.toggleSearchTagQuery('', 'unread'), '#unread');
    assert.equal(helpers.toggleSearchTagQuery('#unread', 'area:ui'), '#unread #area:ui');
    assert.equal(helpers.toggleSearchTagQuery('#unread #area:ui layout', 'unread'), '#area:ui layout');
    assert.equal(helpers.toggleSearchTagQuery('#unread', '#UNREAD'), '');

    const makeBtn = (trig: string) => ({
      closest: () => ({ hidden: false, dataset: { trig } }),
    }) as unknown as EventTarget;
    assert.equal(helpers.resolveOmniboxFilterSwitch(makeBtn('#'), 'quot'), '#quot');
    assert.equal(helpers.resolveOmniboxFilterSwitch(makeBtn('#'), '#unread layout'), '#unread');
    assert.equal(helpers.resolveOmniboxFilterSwitch(makeBtn('#'), '  '), '#');
    assert.equal(helpers.resolveOmniboxFilterSwitch(makeBtn('#'), '##'), '#');
    assert.equal(helpers.resolveOmniboxFilterSwitch(makeBtn('#'), '!bad'), '#');

    // Escape-dismissed '#' suppresses whole-token Backspace so literal '#foo' edits 1 char at a time.
    const txtRange = { startContainer: { nodeType: 3, nodeValue: '#foo', previousSibling: null }, startOffset: 4 } as unknown as Range;
    const allTrigs = () => new Set(['?', '>', '#', '/', '@'] as const);
    assert.deepEqual(helpers.matchOmniboxTokenDelete(txtRange, '#foo', 4, false, allTrigs, false, null), { trigger: '#', start: 1, end: 4 });
    assert.equal(helpers.matchOmniboxTokenDelete(txtRange, '#foo', 4, false, allTrigs, false, '#'), null);

    // buildWorkbenchTagItems: excludes channel/channel:*, keeps declared 0-count facets above 45 live tags, keeps 0-count active tags toggleable.
    const manyLive = Array.from({ length: 45 }, (_, i) => ({
      id: `s-${i}`,
      label: `Setting ${i}`,
      tags: [`section:sec-${String(i).padStart(2, '0')}`, 'channel:main', 'channel', 'plugin_channel'],
    }));
    let appliedQ = '#custom-zero';
    const settingsTags = wb.buildWorkbenchTagItems({
      scopeId: 'settings',
      scopeLabel: 'Settings',
      query: '',
      source: {
        id: 'workbench.settings',
        getTags: () => [
          { tag: 'modified', description: 'Modified', icon: 'edit', alwaysShow: true },
          { tag: 'locked', description: 'Locked', icon: 'lock', alwaysShow: true },
          { tag: 'restart', description: 'Restart', icon: 'refresh-cw', alwaysShow: true },
          { tag: 'advanced', description: 'Advanced', icon: 'settings', alwaysShow: true },
        ],
        getFilter: () => appliedQ,
        applyFilter: (q) => { appliedQ = q; },
        getItems: () => manyLive,
      },
    });
    assert.deepEqual(settingsTags.slice(0, 5).map((i) => i.tagToken), ['custom-zero', 'modified', 'locked', 'restart', 'advanced']);
    assert.equal(settingsTags[0]!.tagActive, true);
    assert.equal(settingsTags[0]!.badge, 'Active \u00b7 0');
    assert.equal(settingsTags[0]!.icon, 'check');
    assert.equal(settingsTags[0]!.insertText, undefined);
    assert.equal(settingsTags.some((i) => i.tagToken === 'channel' || i.tagToken === 'plugin_channel' || i.tagToken?.startsWith('channel:')), false);
    await settingsTags[0]!.onSelect!();
    assert.equal(appliedQ, '');

    // Does not match every item on '#tag' or '#settings' (only actual tag tokens), and matches namespaced segments like '#ui' -> '#area:ui'.
    const taskSrc = {
      id: 'tasks.board',
      getTags: () => [{ tag: 'blocked', description: 'Blocked', alwaysShow: true }],
      getFilter: () => appliedQ,
      applyFilter: (q: string) => { appliedQ = q; },
      getItems: () => [{ id: 't1', label: 'T1', tags: ['blocked', 'area:ui', 'channel:imp::flywheel'] }],
    };
    assert.deepEqual(wb.buildWorkbenchTagItems({ scopeId: 'tasks', scopeLabel: 'Tasks', query: 'tag', source: taskSrc }), []);
    assert.deepEqual(wb.buildWorkbenchTagItems({ scopeId: 'tasks', scopeLabel: 'Tasks', query: 'channel', source: taskSrc }), []);
    assert.deepEqual(wb.buildWorkbenchTagItems({ scopeId: 'tasks', scopeLabel: 'Tasks', query: 'ui', source: taskSrc }).map((i) => i.tagToken), ['area:ui']);

    // Toggles off active filterBox shortcut (?status=blocked / ?filter=unread) and bare status:<tag> (?view=agents&status=working).
    const toggledShortcuts: string[] = [];
    const fakeFb = {
      value: '',
      shortcuts: [{ id: 'status:blocked', label: 'Blocked', active: true }],
      toggleShortcut: (id: string) => { toggledShortcuts.push(id); },
    };
    const scItems = wb.buildWorkbenchTagItems({
      scopeId: 'tasks',
      scopeLabel: 'Tasks',
      query: 'blocked',
      source: taskSrc,
      filterBox: fakeFb as never,
    });
    assert.equal(scItems[0]!.tagActive, true);
    await scItems[0]!.onSelect!();
    assert.deepEqual(toggledShortcuts, ['status:blocked']);

    appliedQ = 'status:working';
    const agentItems = wb.buildWorkbenchTagItems({
      scopeId: 'agents',
      scopeLabel: 'Agents',
      query: 'working',
      source: {
        id: 'swarm.agents',
        getTags: () => [{ tag: 'working', description: 'Working', alwaysShow: true }],
        getFilter: () => appliedQ,
        applyFilter: (q) => { appliedQ = q; },
        getItems: () => [{ id: 'a1', label: 'A1', tags: ['working'] }],
      },
    });
    assert.equal(agentItems[0]!.tagActive, true);
    await agentItems[0]!.onSelect!();
    assert.equal(appliedQ, '');

    // Split-view tagProvider: defaults to active thread scope, exposes [Thread]/[Chat] tag-scopes chips,
    // updates [data-part="active-filters"] on toggle, and hides tag-scopes when query signal aborts.
    const doc = new FakeDoc();
    const host = doc.createElement('div');
    const shell = doc.createElement('div');
    const feedRoot = doc.createElement('div');
    const threadRoot = doc.createElement('div');
    const { wrap, box } = makeDockOmnibox(doc, host);
    (box as unknown as { popupOpen: boolean }).popupOpen = true;
    const ac = new AbortController();
    const feedQ = reactive.signal('');
    const threadQ = reactive.signal('');
    helpers.registerPageSearch(feedRoot as unknown as Element, {
      id: 'swarm.feed',
      filterActive: reactive.computed(() => Boolean(feedQ.value)),
      getTags: () => [{ tag: 'unread', description: 'Unread', alwaysShow: true }],
      getFilter: () => feedQ.peek(),
      applyFilter: (q) => { feedQ.value = q; },
      clearFilter: () => { feedQ.value = ''; },
      getItems: () => [{ id: 'm1', label: 'M1', tags: ['unread', 'feed-only', 'channel:ops'] }],
    }, ac.signal);
    helpers.registerPageSearch(threadRoot as unknown as Element, {
      id: 'swarm.thread',
      filterActive: reactive.computed(() => Boolean(threadQ.value)),
      getTags: () => [{ tag: 'unread', description: 'Unread replies', alwaysShow: true }],
      getFilter: () => threadQ.peek(),
      applyFilter: (q) => { threadQ.value = q; },
      clearFilter: () => { threadQ.value = ''; },
      getItems: () => [{ id: 'r1', label: 'R1', tags: ['unread', 'root'] }],
    }, ac.signal);
    const routeKey = reactive.signal('chat\0t1');
    const threadMeta = { view: 'thread', label: 'Thread', placeholder: 'Search thread' };
    const chatMeta = { view: 'chat', label: 'Chat', placeholder: 'Search chat' };
    const ctrl = wb.createWorkbenchPageSearch({
      omnibox: box as never,
      shell: shell as unknown as HTMLElement,
      filterBarHost: wrap as unknown as HTMLElement,
      getViewRoot: () => threadRoot as unknown as HTMLElement,
      getViewMeta: () => threadMeta,
      getScopes: () => [
        { id: 'thread', label: 'Thread', root: threadRoot as unknown as HTMLElement, meta: threadMeta, filterBox: null },
        { id: 'chat', label: 'Chat', root: feedRoot as unknown as HTMLElement, meta: chatMeta, filterBox: null },
      ],
      routeKey,
      signal: ac.signal,
    });
    assert.equal(ctrl.tagProvider.id, 'workbench.omnibox.tags');
    assert.deepEqual(ctrl.tagProvider.triggers, ['#']);
    box.value = '#';
    const qAc1 = new AbortController();
    const tRows = await ctrl.tagProvider.query({ trigger: '#', query: '', target: null, signal: qAc1.signal });
    assert.deepEqual(tRows.map((r) => r.tagToken), ['unread', 'root']);
    assert.equal(box.dataset['tagView'], 'thread');
    const scopeBar = box.querySelector('[data-part="tag-scopes"]')!;
    assert.equal(scopeBar.hidden, false);
    assert.deepEqual(scopeBar.children.map((c) => c.dataset['scopeId']), ['thread', 'chat']);
    scopeBar.children[1]!.click();
    qAc1.abort();
    const qAc2 = new AbortController();
    const cRows = await ctrl.tagProvider.query({ trigger: '#', query: '', target: null, signal: qAc2.signal });
    assert.deepEqual(cRows.map((r) => r.tagToken), ['unread', 'feed-only']);
    assert.equal(box.dataset['tagView'], 'chat');
    await cRows[0]!.onSelect!();
    assert.equal(feedQ.peek(), '#unread');
    assert.equal(threadQ.peek(), '');
    const strip = wrap.querySelector('[data-part="active-filters"]')!;
    assert.equal(strip.hidden, false);
    // Switching away to '>' aborts query signal, hides tag-scopes, and clears tagView + override.
    box.value = '>';
    qAc2.abort();
    assert.equal(scopeBar.hidden, true);
    assert.equal(box.dataset['tagView'], undefined);
    ac.abort();
  });

  it('13. createWorkbenchPageSearch clears scoped filters on Escape, recovers detached focus & guards Dead IME (task-392)', () => {
    assert.equal(helpers.isImeComposing({ key: 'Dead', isComposing: false, keyCode: 0 }), true);
    assert.equal(helpers.isImeComposing({ key: 'Process', isComposing: false, keyCode: 0 }), true);
    assert.equal(helpers.isPlainEscape({ key: 'Escape' }), true);
    assert.equal(helpers.isPlainEscape({ key: 'Escape' }, true), false);
    assert.equal(helpers.isPlainEscape({ key: 'Escape', isComposing: true }), false);
    assert.equal(helpers.isPlainEscape({ key: 'Escape', keyCode: 229 }), false);
    assert.equal(helpers.isPlainEscape({ key: 'Escape', defaultPrevented: true }), false);
    assert.equal(helpers.isPlainEscape({ key: 'Escape', shiftKey: true }), false);
    assert.equal(helpers.isPlainEscape({ key: 'Escape', ctrlKey: true }), false);
    assert.equal(helpers.isPlainEscape({ key: 'Escape', altKey: true }), false);
    assert.equal(helpers.isPlainEscape({ key: 'Escape', metaKey: true }), false);
    assert.equal(helpers.isPlainEscape({ key: 'Dead' }), false);

    const doc = new FakeDoc();
    const shell = doc.createElement('div');
    const primaryRoot = doc.createElement('div');
    const detailRoot = doc.createElement('div');
    const emptyRoot = doc.createElement('div');
    const standaloneRoot = doc.createElement('div');
    const hiddenWrap = doc.createElement('div');
    hiddenWrap.hidden = true;
    const clearCalls: string[] = [];
    const mkFb = (id: string, init: string) => {
      const fb = doc.createElement('imp-filter-box');
      let v = init;
      Object.defineProperties(fb, {
        value: { get: () => v, set: (n: string) => { v = n; } },
        active: { get: () => v.trim().length > 0 },
        shortcuts: { get: () => [] },
      });
      Object.assign(fb, {
        clear: (reason: string) => { clearCalls.push(`${id}:${reason}`); v = ''; return true; },
        observe: () => () => {},
      });
      return fb;
    };
    hiddenWrap.append(mkFb('hidden', 'stale'));
    standaloneRoot.append(hiddenWrap, mkFb('vis1', 'alpha'), mkFb('vis2', '   '));
    shell.append(primaryRoot, detailRoot, emptyRoot, standaloneRoot);
    doc.body.append(shell);
    const { wrap, box } = makeDockOmnibox(doc, shell);
    const ac = new AbortController();

    const pQ = signal('#unread');
    const dQ = signal('needle');
    const inViewClear = doc.createElement('button');
    detailRoot.append(inViewClear);
    helpers.registerPageSearch(primaryRoot as unknown as Element, {
      id: 'test.primary',
      filterActive: reactive.computed(() => Boolean(pQ.value)),
      getFilter: () => pQ.peek(),
      clearFilter: () => { clearCalls.push('primary'); pQ.value = ''; },
      getItems: () => [],
    }, ac.signal);
    helpers.registerPageSearch(detailRoot as unknown as Element, {
      id: 'test.detail',
      filterActive: reactive.computed(() => Boolean(dQ.value)),
      getFilter: () => dQ.peek(),
      clearFilter: () => { clearCalls.push('detail'); dQ.value = ''; inViewClear.remove(); },
      getItems: () => [],
    }, ac.signal);

    const pMeta = { view: 'primary', label: 'Primary', placeholder: 'Search' };
    const dMeta = { view: 'detail', label: 'Detail', placeholder: 'Search detail' };
    const ctrl = wb.createWorkbenchPageSearch({
      omnibox: box as never,
      shell: shell as unknown as HTMLElement,
      filterBarHost: wrap as unknown as HTMLElement,
      getViewRoot: () => primaryRoot as unknown as HTMLElement,
      getViewMeta: () => pMeta,
      getScopes: () => [
        { id: 'detail', label: 'Detail', root: detailRoot as unknown as HTMLElement, meta: dMeta, filterBox: null },
        { id: 'primary', label: 'Primary', root: primaryRoot as unknown as HTMLElement, meta: pMeta, filterBox: null },
      ],
      routeKey: signal('r1'),
      signal: ac.signal,
    });

    assert.equal(ctrl.hasFilterController(emptyRoot as unknown as HTMLElement), false);
    assert.equal(ctrl.hasActiveFilter(emptyRoot as unknown as HTMLElement), false);
    assert.equal(ctrl.clearFilter(emptyRoot as unknown as HTMLElement), false);
    assert.equal(ctrl.hasFilterController(detailRoot as unknown as HTMLElement), true);
    assert.equal(ctrl.hasActiveFilter(detailRoot as unknown as HTMLElement), true);
    assert.equal(ctrl.hasActiveFilter(primaryRoot as unknown as HTMLElement), true);

    // Clearing detail removes focused in-view Clear button -> recovers focus to detailRoot, keeps primary filter.
    inViewClear.focus();
    assert.equal(ctrl.clearFilter(detailRoot as unknown as HTMLElement, { restoreFocus: true, reason: 'escape' }), true);
    assert.equal(dQ.peek(), '');
    assert.equal(pQ.peek(), '#unread');
    assert.equal(doc.activeElement, detailRoot);
    assert.equal(ctrl.clearFilter(detailRoot as unknown as HTMLElement), false);

    // Clearing primary while focused on its active-filter pill removes pill & recovers focus to primaryRoot on mobile (no omnibox autofocus).
    doc.innerWidth = 443;
    const strip = wrap.querySelector('[data-part="active-filters"]')!;
    const pill = strip.querySelector('[data-part="active-filter"]')!;
    const pillClear = pill.children[1]!;
    pillClear.focus();
    assert.equal(ctrl.clearFilter(primaryRoot as unknown as HTMLElement, { restoreFocus: true, reason: 'escape' }), true);
    assert.equal(pQ.peek(), '');
    assert.equal(strip.hidden, true);
    assert.equal(doc.activeElement, primaryRoot);

    // Standalone root without PageSearchSource clears visible-ancestor <imp-filter-box>es and skips hidden tab panes.
    assert.equal(ctrl.hasActiveFilter(standaloneRoot as unknown as HTMLElement), true);
    assert.equal(ctrl.clearFilter(standaloneRoot as unknown as HTMLElement, { reason: 'escape' }), true);
    assert.equal(ctrl.hasActiveFilter(standaloneRoot as unknown as HTMLElement), false);
    assert.deepEqual(clearCalls, ['detail', 'primary', 'vis1:escape', 'vis2:escape']);
    ac.abort();
  });

  it('14. mounts active-filters before filterBarBefore, sets data-count, and merges visible pressed [data-filter-key] badges (task-fw-3d944bc5523d3a17)', () => {
    const doc = new FakeDoc();
    const shell = doc.createElement('div');
    const bar = doc.createElement('div');
    const title = doc.createElement('nav');
    const right = doc.createElement('div');
    const mkBadge = (key: string) => {
      const b = doc.createElement('button');
      b.setAttribute('data-filter-key', key);
      b.setAttribute('aria-pressed', 'false');
      const pill = doc.createElement('imp-badge');
      pill.textContent = '2';
      b.appendChild(pill);
      return b;
    };
    const unBadge = mkBadge('unread');
    const waitBadge = mkBadge('waiting');
    title.append(waitBadge, unBadge);
    bar.append(title, right);
    const viewRoot = doc.createElement('div');
    shell.append(bar, viewRoot);
    doc.body.append(shell);
    const { wrap, box } = makeDockOmnibox(doc, shell);

    const valSig = signal('');
    const scSig = signal([
      { id: 'waiting', label: 'Waiting on me', active: false },
      { id: 'unread', label: 'Unread', active: false },
      { id: 'working', label: 'Working', active: false },
    ]);
    const filterKey = signal(0);
    const filterBox = {
      open: false,
      hidden: true,
      disabled: false,
      get value() { return valSig.value; },
      get shortcuts() { return scSig.value; },
      get active() { return valSig.value.trim().length > 0 || scSig.value.some((s) => s.active); },
      observe: () => () => {},
      clear() {
        valSig.value = '';
        scSig.value = scSig.peek().map((s) => ({ ...s, active: false }));
        return true;
      },
    } as unknown as NonNullable<WorkbenchPageSearchRequest['filterBox']>;
    const ac = new AbortController();
    const ctrl = wb.createWorkbenchPageSearch({
      omnibox: box as never,
      shell: shell as unknown as HTMLElement,
      filterBarHost: bar as unknown as HTMLElement,
      filterBarBefore: right as unknown as HTMLElement,
      getViewRoot: () => viewRoot as unknown as HTMLElement,
      getViewMeta: () => ({ view: 'chat', label: 'Chat', placeholder: 'Search…' }),
      getScopes: () => [{
        id: 'chat',
        label: 'Chat',
        root: viewRoot as unknown as HTMLElement,
        meta: { view: 'chat', label: 'Chat', placeholder: 'Search…' },
        filterBox,
      }],
      routeKey: signal('chat'),
      filterKey,
      signal: ac.signal,
    });

    // Inactive: zero extra child in topbar or omnibox wrap.
    assert.equal(bar.children.length, 2);
    assert.equal(bar.dataset['hasFilters'], undefined);

    // Single unread shortcut matching pressed visible badge folds with zero duplicate pill.
    unBadge.setAttribute('aria-pressed', 'true');
    scSig.value = scSig.peek().map((s) => ({ ...s, active: s.id === 'unread' }));
    assert.equal(bar.children.length, 2, 'merged filter does not mount active-filters strip');
    assert.equal(wrap.querySelector('[data-part="active-filters"]'), null);
    assert.equal(unBadge.getAttribute('data-filter-merged'), 'true');
    assert.equal(waitBadge.getAttribute('data-filter-merged'), null);
    assert.equal(bar.dataset['hasFilters'], undefined);
    assert.equal(ctrl.hasActiveFilter(viewRoot as unknown as HTMLElement), true, 'Escape still sees merged filter');

    // Multiple badge-backed shortcuts (unread + waiting) both fold when both badges are pressed.
    waitBadge.setAttribute('aria-pressed', 'true');
    scSig.value = scSig.peek().map((s) => ({ ...s, active: s.id === 'unread' || s.id === 'waiting' }));
    assert.equal(bar.querySelector('[data-part="active-filters"]'), null);
    assert.equal(unBadge.getAttribute('data-filter-merged'), 'true');
    assert.equal(waitBadge.getAttribute('data-filter-merged'), 'true');

    // Adding q unmerges badges, mounts strip strictly before right, and sets data-count="3".
    valSig.value = 'Zephyr';
    const strip = bar.querySelector('[data-part="active-filters"]')!;
    assert.ok(strip && !strip.hidden);
    assert.deepEqual(bar.children, [title, strip, right]);
    assert.equal(bar.dataset['hasFilters'], 'true');
    assert.equal(unBadge.getAttribute('data-filter-merged'), null);
    assert.equal(waitBadge.getAttribute('data-filter-merged'), null);
    const pill = strip.querySelector('[data-part="active-filter"]')!;
    assert.equal(pill.children[0]!.getAttribute('data-count'), '3');
    assert.equal(pill.children[0]!.children[1]!.textContent, 'Zephyr \u00b7 Waiting on me \u00b7 Unread');

    // Removing shortcuts while keeping q clears data-count in place on the same pill.
    scSig.value = scSig.peek().map((s) => ({ ...s, active: false }));
    assert.equal(strip.querySelector('[data-part="active-filter"]'), pill);
    assert.equal(pill.children[0]!.getAttribute('data-count'), null);

    // Non-badge shortcut alone stays unmerged without data-count.
    unBadge.setAttribute('aria-pressed', 'false');
    waitBadge.setAttribute('aria-pressed', 'false');
    scSig.value = scSig.peek().map((s) => ({ ...s, active: s.id === 'working' }));
    valSig.value = '';
    assert.equal(strip.hidden, false);
    assert.equal(strip.querySelector('[data-part="active-filter"]')!.children[0]!.getAttribute('data-count'), null);

    // Hidden badge (e.g. split-thread breadcrumb drops channel badge) restores the pill; unhiding re-merges.
    unBadge.setAttribute('aria-pressed', 'true');
    unBadge.hidden = true;
    scSig.value = scSig.peek().map((s) => ({ ...s, active: s.id === 'unread' }));
    assert.equal(strip.hidden, false);
    assert.equal(unBadge.getAttribute('data-filter-merged'), null);
    unBadge.hidden = false;
    filterKey.value++;
    assert.equal(strip.hidden, true);
    assert.equal(bar.dataset['hasFilters'], undefined);
    assert.equal(unBadge.getAttribute('data-filter-merged'), 'true');

    // clearFilter clears merged state cleanly; abort cleans attributes.
    assert.equal(ctrl.clearFilter(viewRoot as unknown as HTMLElement, { reason: 'escape' }), true);
    assert.equal(unBadge.getAttribute('data-filter-merged'), null);
    scSig.value = scSig.peek().map((s) => ({ ...s, active: s.id === 'unread' }));
    assert.equal(unBadge.getAttribute('data-filter-merged'), 'true');
    ac.abort();
    assert.equal(unBadge.getAttribute('data-filter-merged'), null);
    assert.equal(bar.dataset['hasFilters'], undefined);
  });

  it('15. late async rows join the group under the cursor, so a heading never repeats', () => {
    const row = (id: string, category: string, score: number, groupStart = false) =>
      ({ item: { id, label: id, category }, score, spans: [], groupLabel: category, ...(groupStart ? { groupStart } : {}) });
    const cur = [row('v1', 'Views', 90, true), row('v2', 'Views', 80), row('c1', 'Channels', 70, true)];
    const arr = [row('c2', 'Channels', 95, true), row('v3', 'Views', 60, true)];
    const { rows } = helpers.mergeAsyncOmniboxRows(cur, arr, 0, (it) => it.id, {});
    assert.deepEqual(rows.map((r) => r.item.id).sort(), ['c1', 'c2', 'v1', 'v2', 'v3']);
    assert.deepEqual(rows.filter((r) => r.groupStart).map((r) => r.groupLabel), ['Views', 'Channels']);
  });

  it('16. searchPlainText drops Markdown but keeps prose, paths and lone symbols', () => {
    assert.equal(helpers.searchPlainText('## Gate\n- [x] **Ship** `a_b.ts`\n| a | b |\n|---|---|\n[docs](https://x.test/y)'), 'Gate Ship a_b.ts a b docs');
    assert.equal(helpers.searchPlainText('2 * 3 in snake_case_name > 5'), '2 * 3 in snake_case_name > 5');
  });
});
