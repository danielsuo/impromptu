// Deterministic unit tests for atomic stylesheet swapping, interrupted-load/overlay-swap
// recovery, and static-shell plugin CSS boot ordering (task-fw-1be19ef922b72ad5).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { HotReloadOutcome, WorkbenchPluginEntry, WorkbenchPluginManifest } from '../shell';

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

const [wb, shellBoot] = await Promise.all([
  import('../index.ts'),
  import('../../../../clients/web/shell/shell_boot.ts'),
]);

const ORIGIN = 'http://127.0.0.1:7700';
const H1 = '1111111111111111';
const H2 = '2222222222222222';
const H3 = '3333333333333333';

const camelToDataAttr = (k: string): string =>
  `data-${k.replace(/[A-Z]/g, (ch) => `-${ch.toLowerCase()}`)}`;
const dataAttrToCamel = (attr: string): string =>
  attr.slice(5).replace(/-([a-z])/g, (_m, ch: string) => ch.toUpperCase());

interface FakeSheet {
  readonly cssRules?: readonly unknown[];
}

class FakeLink {
  readonly tagName = 'LINK';
  rel = '';
  disabled = false;
  sheet: FakeSheet | null = null;
  removed = false;
  private readonly attrs = new Map<string, string>();
  private readonly listeners = new Map<string, Set<() => void>>();
  private readonly head: FakeLink[];
  private readonly onInsert: (link: FakeLink) => void;
  readonly dataset: Record<string, string>;

  constructor(head: FakeLink[], onInsert: (link: FakeLink) => void) {
    this.head = head;
    this.onInsert = onInsert;
    this.dataset = new Proxy<Record<string, string>>({}, {
      get: (_t, prop) => (typeof prop === 'string' ? this.attrs.get(camelToDataAttr(prop)) : undefined),
      set: (_t, prop, val) => {
        if (typeof prop === 'string') this.attrs.set(camelToDataAttr(prop), String(val));
        return true;
      },
      deleteProperty: (_t, prop) => {
        if (typeof prop === 'string') this.attrs.delete(camelToDataAttr(prop));
        return true;
      },
      has: (_t, prop) => typeof prop === 'string' && this.attrs.has(camelToDataAttr(prop)),
      ownKeys: () => [...this.attrs.keys()].filter((k) => k.startsWith('data-')).map(dataAttrToCamel),
      getOwnPropertyDescriptor: (_t, prop) => {
        if (typeof prop !== 'string') return undefined;
        const v = this.attrs.get(camelToDataAttr(prop));
        return v === undefined ? undefined : { value: v, enumerable: true, configurable: true, writable: true };
      },
    });
  }

  get href(): string {
    return this.attrs.get('href') ?? '';
  }

  set href(v: string) {
    this.attrs.set('href', v);
  }

  get attributes(): Array<{ readonly name: string; readonly value: string }> {
    return [...this.attrs.entries()].map(([name, value]) => ({ name, value }));
  }

  getAttribute(name: string): string | null {
    return this.attrs.get(name) ?? null;
  }

  setAttribute(name: string, value: string): void {
    this.attrs.set(name, value);
  }

  addEventListener(type: string, fn: () => void): void {
    let set = this.listeners.get(type);
    if (!set) {
      set = new Set();
      this.listeners.set(type, set);
    }
    set.add(fn);
  }

  removeEventListener(type: string, fn: () => void): void {
    this.listeners.get(type)?.delete(fn);
  }

  after(node: FakeLink): void {
    const idx = this.head.indexOf(this);
    if (idx >= 0) this.head.splice(idx + 1, 0, node);
    else this.head.push(node);
    this.onInsert(node);
  }

  before(node: FakeLink): void {
    const idx = this.head.indexOf(this);
    if (idx >= 0) this.head.splice(idx, 0, node);
    else this.head.unshift(node);
    this.onInsert(node);
  }

  remove(): void {
    this.removed = true;
    const idx = this.head.indexOf(this);
    if (idx >= 0) this.head.splice(idx, 1);
  }

  fire(type: 'load' | 'error'): void {
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn();
  }
}

function makeFakeDoc(opts?: {
  readyState?: DocumentReadyState;
  onInsert?: (link: FakeLink) => void;
  resourceStatuses?: Map<string, number>;
}) {
  const links: FakeLink[] = [];
  const inserted: FakeLink[] = [];
  const winListeners = new Map<string, Set<() => void>>();
  let readyState: DocumentReadyState = opts?.readyState ?? 'complete';
  const statuses = opts?.resourceStatuses ?? new Map<string, number>();
  const handleInsert = (link: FakeLink): void => {
    inserted.push(link);
    opts?.onInsert?.(link);
  };
  const win = {
    location: { origin: ORIGIN },
    performance: {
      getEntriesByName: (name: string) => {
        const status = statuses.get(name);
        return status === undefined ? [] : [{ responseStatus: status }];
      },
    },
    addEventListener: (type: string, fn: () => void) => {
      let s = winListeners.get(type);
      if (!s) { s = new Set(); winListeners.set(type, s); }
      s.add(fn);
    },
    removeEventListener: (type: string, fn: () => void) => {
      winListeners.get(type)?.delete(fn);
    },
  };
  const doc = {
    get readyState() { return readyState; },
    defaultView: win,
    head: {
      append: (node: FakeLink) => {
        links.push(node);
        handleInsert(node);
      },
      querySelectorAll: () => links.filter((l) => l.rel === 'stylesheet'),
    },
    createElement: () => new FakeLink(links, handleInsert),
  } as unknown as Document;

  const seedLink = (href: string, init?: {
    plugin?: string;
    pluginBundle?: boolean;
    uiBundle?: boolean;
    lazy?: string;
    sheet?: FakeSheet | null;
    state?: string;
  }): FakeLink => {
    const l = new FakeLink(links, handleInsert);
    l.rel = 'stylesheet';
    l.setAttribute('href', href);
    if (init?.plugin) l.dataset['impPluginCss'] = init.plugin;
    if (init?.pluginBundle) l.dataset['impPluginBundle'] = '1';
    if (init?.uiBundle) l.dataset['impUiBundle'] = '1';
    if (init?.lazy) l.dataset['impLazy'] = init.lazy;
    if (init?.state) l.dataset['impCssState'] = init.state;
    l.sheet = init?.sheet === undefined ? { cssRules: [{}] } : init.sheet;
    links.push(l);
    return l;
  };

  return {
    doc,
    links,
    inserted,
    seedLink,
    setReadyState: (rs: DocumentReadyState) => { readyState = rs; },
    fireWindowLoad: () => {
      readyState = 'complete';
      for (const fn of [...(winListeners.get('load') ?? [])]) fn();
    },
  };
}

const isPluginAssetUrl = (u: string): boolean => u.startsWith('/plugin-assets/');
const sleep = (ms: number): Promise<void> => new Promise((r) => setTimeout(r, ms));
const flush = async (): Promise<void> => { await Promise.resolve(); await Promise.resolve(); };

const makePlugin = (name: string, hash: string, bundled = true): WorkbenchPluginEntry => ({
  name,
  sha16: hash,
  trust: 'first-party',
  ring: 'ring1a',
  entryUrl: `/plugin-assets/${name}/${hash}/ui/dist/index.js`,
  ...(name === 'workbench' ? { bootUrl: `/plugin-assets/${name}/${hash}/ui/dist/boot.js` } : {}),
  ...(bundled
    ? {
        styleBundleUrl: `/plugin-assets/${name}/${hash}/ui/bundle.css`,
        styleUrls: [
          `/plugin-assets/${name}/${hash}/ui/shell.css`,
          `/plugin-assets/${name}/${hash}/ui/topbar.css`,
        ],
      }
    : {
        styleUrls: [
          `/plugin-assets/${name}/${hash}/ui/shell.css`,
          `/plugin-assets/${name}/${hash}/ui/topbar.css`,
        ],
      }),
});

const makeManifest = (uiHash: string, wbHash: string, uiVersion: string, extra: WorkbenchPluginEntry[] = []): WorkbenchPluginManifest => ({
  ok: true,
  uiVersion,
  assetManifestHash: uiHash,
  enabled: [makePlugin('swarm', H1), makePlugin('workbench', wbHash), ...extra],
  disabled: [],
});

describe('stylesheet atomic swap & recovery (task-fw-1be19ef922b72ad5)', () => {
  it('swapStylesheetsInPlace keeps oldLink on error, empty bundle, timeout, and slow (>500ms) loads', async () => {
    const f = makeFakeDoc();
    const oldWb = f.seedLink(`/plugin-assets/workbench/${H1}/ui/bundle.css`, { plugin: 'workbench', pluginBundle: true });
    const lazy = f.seedLink(`/assets/${H1}/ui/components/canvas_annotator.css`, { lazy: 'canvas-annotator' });
    const external = f.seedLink('https://cdn.example.com/ext.css');

    // Error keeps oldLink and discards failed candidate; lazy and cross-origin links are untouched.
    let settled: { swapped: number; applied: number; failed: number } | null = null;
    const count = wb.swapStylesheetsInPlace(f.doc, 'css-err', {
      timeoutMs: 200,
      onSettled: (r) => { settled = r; },
    });
    assert.equal(count, 1);
    assert.equal(f.inserted.length, 1);
    const failedNext = f.inserted[0]!;
    failedNext.fire('error');
    assert.equal(oldWb.removed, false);
    assert.equal(oldWb.dataset['impCssSwapping'], undefined);
    assert.equal(failedNext.removed, true);
    assert.equal(lazy.removed, false);
    assert.equal(external.removed, false);
    assert.deepEqual(settled, { swapped: 1, applied: 0, failed: 1 });

    // 0-rule bundle response is also rejected without dropping oldLink.
    wb.swapStylesheetsInPlace(f.doc, 'css-empty', { timeoutMs: 200 });
    const emptyNext = f.inserted[1]!;
    emptyNext.sheet = { cssRules: [] };
    emptyNext.fire('load');
    assert.equal(oldWb.removed, false);
    assert.equal(emptyNext.removed, true);

    // Timeout discards pending candidate and preserves oldLink.
    let timedOut: { swapped: number; applied: number; failed: number } | null = null;
    wb.swapStylesheetsInPlace(f.doc, 'css-timeout', {
      timeoutMs: 25,
      onSettled: (r) => { timedOut = r; },
    });
    const slowDrop = f.inserted[2]!;
    await sleep(45);
    assert.equal(oldWb.removed, false);
    assert.equal(slowDrop.removed, true);
    assert.deepEqual(timedOut, { swapped: 1, applied: 0, failed: 1 });

    // Slow mobile load (>500ms, under default 8s timeout) never flashes unstyled before load.
    let applied: { swapped: number; applied: number; failed: number } | null = null;
    wb.swapStylesheetsInPlace(f.doc, 'css-slow', {
      onSettled: (r) => { applied = r; },
    });
    const slowOk = f.inserted[3]!;
    await sleep(550);
    assert.equal(oldWb.removed, false, 'oldLink must remain mounted past legacy 500ms timer');
    slowOk.sheet = { cssRules: [{}] };
    slowOk.fire('load');
    assert.equal(oldWb.removed, true);
    assert.equal(slowOk.removed, false);
    assert.equal(slowOk.dataset['impCssPending'], undefined);
    assert.equal(slowOk.dataset['impCssState'], 'loaded');
    assert.deepEqual(applied, { swapped: 1, applied: 1, failed: 0 });
  });

  it('swapStylesheetsInPlace rewrites rotated hashes, skips unchanged, cancels superseded/rolled-back swaps, and handles bundle <-> unbundled atomically', () => {
    const f = makeFakeDoc();
    const ui = f.seedLink(`/assets/${H1}/ui/bundle.css`, { uiBundle: true });
    const wbLink = f.seedLink(`/plugin-assets/workbench/${H1}/ui/bundle.css`, { plugin: 'workbench', pluginBundle: true });
    const swarm = f.seedLink(`/plugin-assets/swarm/${H1}/ui/bundle.css`, { plugin: 'swarm', pluginBundle: true });

    // Rotate ui + workbench to H2, leave swarm at H1 -> only 2 swapped (clean URLs, no ?v=).
    const n1 = wb.swapStylesheetsInPlace(f.doc, 'v2', {
      assetManifestHash: H2,
      plugins: [makePlugin('workbench', H2), makePlugin('swarm', H1)],
      isPluginAssetUrl,
    });
    assert.equal(n1, 2);
    const [uiV2, wbV2] = f.inserted;
    assert.equal(uiV2!.href, `/assets/${H2}/ui/bundle.css`);
    assert.equal(wbV2!.href, `/plugin-assets/workbench/${H2}/ui/bundle.css`);

    // Roll back ui to H1 and supersede workbench with unbundled H3 while H2 is still pending.
    const n2 = wb.swapStylesheetsInPlace(f.doc, 'v3', {
      assetManifestHash: H1,
      plugins: [makePlugin('workbench', H3, false), makePlugin('swarm', H1)],
      isPluginAssetUrl,
    });
    assert.equal(n2, 1);
    assert.equal(uiV2!.removed, true, 'rollback to loaded H1 cancels pending H2 swap');
    assert.equal(ui.removed, false);
    assert.equal(wbV2!.removed, true, 'superseded H2 workbench swap cancelled');
    const [wbShell, wbTopbar] = f.inserted.slice(2);
    assert.equal(wbShell!.href, `/plugin-assets/workbench/${H3}/ui/shell.css`);
    assert.equal(wbTopbar!.href, `/plugin-assets/workbench/${H3}/ui/topbar.css`);

    // Partial failure of unbundled pair rolls back BOTH new links and keeps old bundle.
    wbShell!.sheet = { cssRules: [{}] };
    wbShell!.fire('load');
    assert.equal(wbLink.removed, false);
    wbTopbar!.fire('error');
    assert.equal(wbLink.removed, false);
    assert.equal(wbShell!.removed, true);
    assert.equal(wbTopbar!.removed, true);
    assert.equal(swarm.removed, false);

    // Full load of unbundled pair atomically removes old bundle in place (before swarm).
    wb.swapStylesheetsInPlace(f.doc, 'v3b', {
      assetManifestHash: H1,
      plugins: [makePlugin('workbench', H3, false), makePlugin('swarm', H1)],
      isPluginAssetUrl,
    });
    const [wbShell2, wbTopbar2] = f.inserted.slice(4);
    wbShell2!.sheet = { cssRules: [{}] };
    wbShell2!.fire('load');
    wbTopbar2!.sheet = { cssRules: [{}] };
    wbTopbar2!.fire('load');
    assert.equal(wbLink.removed, true);
    assert.deepEqual(f.links.map((l) => l.href), [
      `/assets/${H1}/ui/bundle.css`,
      `/plugin-assets/workbench/${H3}/ui/shell.css`,
      `/plugin-assets/workbench/${H3}/ui/topbar.css`,
      `/plugin-assets/swarm/${H1}/ui/bundle.css`,
    ]);
  });

  it('performs zero DOM mutations or fetches on healthy sheets and waits on in-flight sheets', async () => {
    const f = makeFakeDoc({ readyState: 'interactive' });
    f.seedLink(`/assets/${H1}/ui/bundle.css`, { uiBundle: true });
    const wbLink = f.seedLink(`/plugin-assets/workbench/${H1}/ui/bundle.css`, {
      plugin: 'workbench',
      pluginBundle: true,
      sheet: null,
    });
    let fetches = 0;
    let criticalReady = 0;
    const ctrl = wb.createStylesheetRecoveryController({
      doc: f.doc,
      isPluginAssetUrl,
      fetchManifest: async () => { fetches += 1; return makeManifest(H1, H1, 'aaaa1111bbbb2222'); },
      onCriticalReady: () => { criticalReady += 1; },
      bootWaitMs: 200,
      loadTimeoutMs: 200,
    });
    assert.equal(ctrl.hasUnloadedCriticalStyles(), true);
    // Concurrent ensurePluginStyles + recover(refreshManifest: true) must NOT double-fetch or fetch manifest while in-flight.
    const p1 = ctrl.recover({ refreshManifest: true });
    const p2 = ctrl.ensurePluginStyles(makePlugin('workbench', H1));
    await flush();
    assert.equal(f.inserted.length, 0);
    assert.equal(fetches, 0);
    wbLink.sheet = { cssRules: [{}] };
    wbLink.fire('load');
    assert.equal(await p1, true);
    assert.equal(await p2, true);
    assert.equal(f.inserted.length, 0);
    assert.equal(fetches, 0);
    assert.ok(criticalReady >= 1);

    // Subsequent reconnect check on healthy page is a strict no-op.
    assert.equal(ctrl.hasUnloadedStyles(), false);
    assert.equal(await ctrl.recover({ resetBackoff: true, refreshManifest: true }), true);
    assert.equal(f.inserted.length, 0);
    assert.equal(fetches, 0);
    ctrl.dispose();
  });

  it('recovers failed SSR workbench CSS via exact URL first, then rotated overlay manifest hash when reload is deferred', async () => {
    const errors: string[] = [];
    const seenBuilds: string[] = [];
    const f = makeFakeDoc({
      readyState: 'interactive',
      resourceStatuses: new Map([[`${ORIGIN}/plugin-assets/workbench/${H1}/ui/bundle.css`, 404]]),
      onInsert: (link) => {
        queueMicrotask(() => {
          if (link.href.startsWith(`/plugin-assets/workbench/${H2}/ui/bundle.css`)) {
            link.sheet = { cssRules: [{}] };
            link.fire('load');
          } else {
            link.fire('error');
          }
        });
      },
    });
    f.seedLink(`/assets/${H1}/ui/bundle.css`, { uiBundle: true });
    const deadWb = f.seedLink(`/plugin-assets/workbench/${H1}/ui/bundle.css`, {
      plugin: 'workbench',
      pluginBundle: true,
      sheet: null,
    });
    f.seedLink(`/plugin-assets/swarm/${H1}/ui/bundle.css`, { plugin: 'swarm', pluginBundle: true });

    let criticalReady = false;
    const ctrl = wb.createStylesheetRecoveryController({
      doc: f.doc,
      isPluginAssetUrl,
      fetchManifest: async () => makeManifest(H2, H2, 'dddd4444bbbb2222'),
      onServerBuild: (ver): HotReloadOutcome => {
        seenBuilds.push(ver);
        return 'prompted';
      },
      onError: (msg) => errors.push(msg),
      onCriticalReady: () => { criticalReady = true; },
      retryDelaysMs: [10],
      bootWaitMs: 100,
      loadTimeoutMs: 200,
    });
    ctrl.setManifest(makeManifest(H1, H1, 'aaaa1111bbbb2222'));

    // First pass tries exact H1 URL immediately (404 detected via ResourceTiming) and fails.
    assert.equal(await ctrl.recover(), false);
    assert.equal(f.inserted[0]!.href, `/plugin-assets/workbench/${H1}/ui/bundle.css`);
    assert.equal(criticalReady, false);

    // Scheduled backoff refreshes /api/mvp/plugins, notifies hotReload (deferred), and loads exact H2 URL
    // while leaving already-loaded H1 ui/bundle.css and swarm/bundle.css untouched.
    await sleep(40);
    assert.equal(ctrl.hasUnloadedStyles(), false);
    assert.equal(criticalReady, true);
    assert.equal(deadWb.removed, true);
    assert.deepEqual(seenBuilds, ['dddd4444bbbb2222']);
    assert.equal(f.inserted[1]!.href, `/plugin-assets/workbench/${H2}/ui/bundle.css`);
    assert.deepEqual(f.links.map((l) => l.href), [
      `/assets/${H1}/ui/bundle.css`,
      `/plugin-assets/workbench/${H2}/ui/bundle.css`,
      `/plugin-assets/swarm/${H1}/ui/bundle.css`,
    ]);
    assert.deepEqual(errors, [`stylesheet failed to load: /plugin-assets/workbench/${H1}/ui/bundle.css`]);
    ctrl.dispose();
  });

  it('cache-busts 0-rule truncated bundles online and recovers after exhausted backoff on reconnect', async () => {
    let serverUp = false;
    const f = makeFakeDoc({
      onInsert: (link) => {
        queueMicrotask(() => {
          if (serverUp && link.href.includes('_imp_css_r=')) {
            link.sheet = { cssRules: [{}] };
            link.fire('load');
          } else {
            link.fire('error');
          }
        });
      },
    });
    const emptyUi = f.seedLink(`/assets/${H1}/ui/bundle.css`, { uiBundle: true, sheet: { cssRules: [] } });
    const emptyWb = f.seedLink(`/plugin-assets/workbench/${H1}/ui/bundle.css`, {
      plugin: 'workbench',
      pluginBundle: true,
      sheet: { cssRules: [] },
    });
    assert.equal(wb.isStylesheetLinkLoaded(emptyUi as unknown as HTMLLinkElement), false);
    assert.equal(wb.isStylesheetLinkLoaded(emptyWb as unknown as HTMLLinkElement), false);

    const ctrl = wb.createStylesheetRecoveryController({
      doc: f.doc,
      isPluginAssetUrl,
      retryDelaysMs: [5],
      loadTimeoutMs: 100,
    });
    assert.equal(await ctrl.recover(), false);
    assert.ok(f.inserted[0]!.href.includes('_imp_css_r='), 'empty bundle must bypass cached 200 immediately');
    assert.ok(f.inserted[1]!.href.includes('_imp_css_r='), 'empty workbench bundle must bypass cached 200 immediately');
    await sleep(25);
    const attemptsAfterBackoff = f.inserted.length;
    assert.equal(attemptsAfterBackoff, 4, 'bounded to initial attempt + 1 scheduled retry');
    assert.equal(ctrl.hasUnloadedStyles(), true);

    // Server comes back; SSE/online reconnect resets backoff and heals both sheets.
    serverUp = true;
    assert.equal(await ctrl.recover({ resetBackoff: true }), true);
    assert.equal(emptyUi.removed, true);
    assert.equal(emptyWb.removed, true);
    assert.equal(ctrl.hasUnloadedStyles(), false);
    ctrl.dispose();
  });

  it('keeps old CSS when swapForCssBuild fails mid-restart and completes swap on reconnect, and respects cross-version guard', async () => {
    let manifestOk = false;
    const f = makeFakeDoc({
      onInsert: (link) => {
        queueMicrotask(() => {
          link.sheet = { cssRules: [{}] };
          link.fire('load');
        });
      },
    });
    const oldWb = f.seedLink(`/plugin-assets/workbench/${H1}/ui/bundle.css`, { plugin: 'workbench', pluginBundle: true });
    const ctrl = wb.createStylesheetRecoveryController({
      doc: f.doc,
      isPluginAssetUrl,
      fetchManifest: async () => (manifestOk
        ? makeManifest(H1, H2, 'aaaa1111cccc3333')
        : { ok: false, enabled: [], disabled: [] }),
      retryDelaysMs: [],
      loadTimeoutMs: 100,
    });
    assert.equal(await ctrl.swapForCssBuild('aaaa1111cccc3333'), false);
    assert.equal(oldWb.removed, false);
    assert.equal(f.inserted.length, 0, 'must not blindly request stale immutable <sha16>?v= while manifest is down');
    assert.equal(ctrl.hasUnloadedStyles(), true, 'pending CSS swap stays queued for reconnect');

    manifestOk = true;
    assert.equal(await ctrl.recover({ resetBackoff: true, refreshManifest: true }), true);
    assert.equal(oldWb.removed, true);
    assert.equal(f.links.some((l) => l.href === `/plugin-assets/workbench/${H2}/ui/bundle.css`), true);
    assert.equal(ctrl.hasUnloadedStyles(), false);
    ctrl.dispose();

    // Native cold-offline static shell refuses cross-version manifest CSS and uses exact URL offline.
    const f2 = makeFakeDoc({
      onInsert: (link) => { queueMicrotask(() => { link.fire('error'); }); },
    });
    f2.seedLink(`/plugin-assets/workbench/${H1}/ui/bundle.css`, { plugin: 'workbench', pluginBundle: true, sheet: null });
    let offline = false;
    const strictCtrl = wb.createStylesheetRecoveryController({
      doc: f2.doc,
      isPluginAssetUrl,
      isOffline: () => offline,
      allowCrossVersionManifest: false,
      expectedUiVersion: 'v1',
      expectedManifestHash: H1,
      fetchManifest: async () => makeManifest(H2, H2, 'v2'),
      retryDelaysMs: [],
      loadTimeoutMs: 100,
    });
    assert.equal(await strictCtrl.recover({ refreshManifest: true }), false);
    assert.equal(f2.inserted[0]!.href, `/plugin-assets/workbench/${H1}/ui/bundle.css`);
    offline = true;
    assert.equal(await strictCtrl.recover({ resetBackoff: true }), false);
    assert.equal(f2.inserted[1]!.href, `/plugin-assets/workbench/${H1}/ui/bundle.css`, 'offline retry keeps exact SW-cacheable URL');
    strictCtrl.dispose();
  });

  it('inserts missing workbench CSS before sibling plugins and stops retrying on abort or disabled plugin', async () => {
    const f = makeFakeDoc({
      onInsert: (link) => {
        queueMicrotask(() => {
          link.sheet = { cssRules: [{}] };
          link.fire('load');
        });
      },
    });
    f.seedLink(`/plugin-assets/swarm/${H1}/ui/bundle.css`, { plugin: 'swarm', pluginBundle: true });
    f.seedLink(`/plugin-assets/retired/${H1}/ui/retired.css`, { plugin: 'retired', sheet: null });
    const ac = new AbortController();
    const ctrl = wb.createStylesheetRecoveryController({
      doc: f.doc,
      isPluginAssetUrl,
      signal: ac.signal,
      retryDelaysMs: [10],
      loadTimeoutMs: 100,
    });
    ctrl.setManifest({
      ok: true,
      uiVersion: 'v1',
      assetManifestHash: H1,
      enabled: [makePlugin('swarm', H1), makePlugin('workbench', H1)],
      disabled: ['retired'],
    });
    assert.equal(await ctrl.recover(), true);
    assert.equal(f.links[0]!.dataset['impPluginCss'], 'workbench');
    assert.equal(f.links[1]!.dataset['impPluginCss'], 'swarm');
    assert.equal(f.inserted.length, 1, 'disabled plugin stylesheet is not retried');

    // shell.ts must load workbench styles in loadAndRegisterEntries while skipping JS re-import.
    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    assert.match(
      shellSrc,
      /const wbEntry = entries\.find\(\s*\(e\) => e\.name === 'workbench' && !disabledSet\.has\(e\.name\) && isFirstPartyPluginEntry\(e\),\s*\);/,
    );
    assert.match(shellSrc, /const wbCssReady = wbEntry \? ensurePluginStylesLoaded\(wbEntry\) : Promise\.resolve\(true\);/);

    ac.abort();
    assert.equal(await ctrl.recover({ resetBackoff: true }), false);
  });

  it('detects Chromium non-null failed sheets (SecurityError on reset, 0-rule on 404) and accepts genuinely empty non-bundle load', async () => {
    const opaqueResetSheet = {
      get cssRules(): readonly unknown[] {
        throw new DOMException('Cannot access rules', 'SecurityError');
      },
    };
    const f = makeFakeDoc({
      readyState: 'interactive',
      resourceStatuses: new Map([
        [`${ORIGIN}/plugin-assets/workbench/${H1}/ui/bundle.css`, 0],
        [`${ORIGIN}/plugin-assets/models/${H1}/ui/quota.css`, 404],
      ]),
      onInsert: (link) => {
        queueMicrotask(() => {
          link.sheet = link.href.includes('/empty_plugin/') ? { cssRules: [] } : { cssRules: [{}] };
          link.fire('load');
        });
      },
    });
    const resetWb = f.seedLink(`/plugin-assets/workbench/${H1}/ui/bundle.css`, {
      plugin: 'workbench',
      pluginBundle: true,
      sheet: opaqueResetSheet,
    });
    const notFoundQuota = f.seedLink(`/plugin-assets/models/${H1}/ui/quota.css`, {
      plugin: 'models',
      sheet: { cssRules: [] },
    });
    const emptyPlugin = f.seedLink(`/plugin-assets/empty_plugin/${H1}/ui/empty.css`, {
      plugin: 'empty_plugin',
      sheet: { cssRules: [] },
    });
    assert.equal(wb.isStylesheetLinkLoaded(resetWb as unknown as HTMLLinkElement), false);
    assert.equal(wb.isStylesheetLinkLoaded(notFoundQuota as unknown as HTMLLinkElement), false);
    assert.equal(wb.isStylesheetLinkLoaded(emptyPlugin as unknown as HTMLLinkElement), false);

    const ctrl = wb.createStylesheetRecoveryController({
      doc: f.doc,
      isPluginAssetUrl,
      retryDelaysMs: [],
      loadTimeoutMs: 100,
    });
    assert.equal(ctrl.hasUnloadedCriticalStyles(), true);
    assert.equal(await ctrl.recover(), true);
    // Reset and 404 retry with exact URLs first (no cache-bust query).
    assert.equal(f.inserted[0]!.href, `/plugin-assets/workbench/${H1}/ui/bundle.css`);
    assert.equal(f.inserted[1]!.href, `/plugin-assets/models/${H1}/ui/quota.css`);
    // Genuinely empty non-bundle plugin sheet completes load once and stays loaded.
    assert.equal(ctrl.hasUnloadedStyles(), false);
    assert.equal(resetWb.removed, true);
    assert.equal(notFoundQuota.removed, true);
    assert.equal(emptyPlugin.removed, true);
    ctrl.dispose();
  });

  it('shell_boot fetches manifest when session.bootUrl exists without manifest and orders workbench CSS first', () => {
    assert.equal(
      shellBoot.shouldFetchShellManifest({
        bootUrl: `/plugin-assets/workbench/${H1}/ui/dist/boot.js`,
        hasManifest: false,
        hasNativeWarm: false,
        online: true,
      }),
      true,
    );
    assert.equal(
      shellBoot.shouldFetchShellManifest({
        bootUrl: `/plugin-assets/workbench/${H1}/ui/dist/boot.js`,
        hasManifest: true,
        hasNativeWarm: false,
        online: true,
      }),
      false,
    );
    assert.equal(
      shellBoot.shouldFetchShellManifest({
        bootUrl: `/plugin-assets/workbench/${H1}/ui/dist/boot.js`,
        hasManifest: false,
        hasNativeWarm: true,
        online: false,
      }),
      false,
    );
    const ordered = shellBoot.orderShellPluginStyles(
      {
        ui_version: 'v1',
        asset_manifest_hash: H1,
        enabled: [
          { name: 'flywheel', styleUrls: [`/imp/plugin-assets/flywheel/${H1}/ui/flywheel.css`] },
          { name: 'swarm', styleBundleUrl: `/imp/plugin-assets/swarm/${H1}/ui/bundle.css` },
          {
            name: 'workbench',
            styleBundleUrl: `/imp/plugin-assets/workbench/${H1}/ui/bundle.css`,
            styleUrls: [`/imp/plugin-assets/workbench/${H1}/ui/shell.css`],
          },
          { name: 'evil', styleUrls: ['https://evil.example.com/plugin-assets/x.css'] },
        ],
      },
      'https://lab.example.com',
      '/imp',
    );
    assert.deepEqual(ordered, [
      { name: 'workbench', href: `/imp/plugin-assets/workbench/${H1}/ui/bundle.css`, bundle: true },
      { name: 'flywheel', href: `/imp/plugin-assets/flywheel/${H1}/ui/flywheel.css`, bundle: false },
      { name: 'swarm', href: `/imp/plugin-assets/swarm/${H1}/ui/bundle.css`, bundle: true },
    ]);
  });
});
