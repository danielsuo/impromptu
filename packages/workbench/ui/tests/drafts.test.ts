// Unit regression tests for origin-aware OmniboxDraft/DraftStore, lazy workbench.drafts
// page resolution, route sanitization, filtering, partitioning, and reversible discard (task-371).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const WB_UI = resolve(TEST_DIR, '..');
const REPO_ROOT = resolve(TEST_DIR, '../../../..');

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
      const stem = specifier.endsWith('.js') ? specifier.slice(0, -3) : !extname(specifier) ? specifier : '';
      if (stem) {
        const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${stem}.ts`);
        if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof globalThis.HTMLElement === 'undefined') {
  (globalThis as Record<string, unknown>)['HTMLElement'] = class HTMLElement {};
}

function collectStaticDistClosure(entryFile: string): Set<string> {
  const distDir = resolve(WB_UI, 'dist');
  const seen = new Set<string>();
  const queue = [entryFile];
  const staticRe = /(?:^|\n)\s*(?:import|export)\s+(?:[^'"\n]*?\s+from\s+)?['"](\.[^'"]+)['"]/g;
  while (queue.length > 0) {
    const cur = queue.shift()!;
    if (seen.has(cur)) continue;
    seen.add(cur);
    const src = readFileSync(resolve(distDir, cur), 'utf8');
    for (const m of src.matchAll(staticRe)) {
      let rel = m[1]!.replace(/^\.\//, '');
      if (!rel.endsWith('.js')) rel += '.js';
      if (existsSync(resolve(distDir, rel))) queue.push(rel);
    }
  }
  return seen;
}

describe('Omnibox Drafts contract & lazy workbench.drafts (task-371)', () => {
  it('1. declares drafts as secondary nav="none" (nav_order 22), removes topbar/omnibox trigger, keeps default.layout.json & boot/index closures free of drafts.js, and keeps settings as workbench-only default', async () => {
    const pages = await import('../pages.ts');
    const toml = readFileSync(resolve(WB_UI, '../plugin.toml'), 'utf8');
    assert.match(toml, /kind = "workbench\.drafts"/);
    assert.match(toml, /id = "drafts"/);
    assert.match(toml, /slash = "drafts"/);
    const draftsPageBlock = toml.slice(toml.indexOf('id = "drafts"'));
    assert.match(draftsPageBlock, /nav = "none"/);
    assert.match(draftsPageBlock, /nav_order = 22/);
    assert.match(draftsPageBlock, /default_priority = 999/);
    assert.match(draftsPageBlock, /widget = "workbench\.drafts"/);

    for (const rel of ['shell.ts', 'omnibox.ts', 'omnibox.css', 'topbar.css']) {
      const src = readFileSync(resolve(WB_UI, rel), 'utf8');
      assert.doesNotMatch(src, /draftsTriggerAnchor|drafts-trigger|imp-wb-drafts-btn|onOpenDrafts|onDraftsIntent/, `${rel} must not retain legacy drafts trigger`);
    }

    const layout = JSON.parse(readFileSync(resolve(WB_UI, 'layouts/default.layout.json'), 'utf8')) as {
      document: { root: { children: Array<{ id: string; children?: Array<{ id: string }> }> } };
    };
    const views = layout.document.root.children.find((c) => c.id === 'views');
    assert.deepEqual(views?.children?.map((c) => c.id), ['settings']);

    assert.equal(existsSync(resolve(WB_UI, 'dist/drafts.js')), true, 'dist/drafts.js built');
    assert.equal(collectStaticDistClosure('boot.js').has('drafts.js'), false, 'drafts.js excluded from boot.js');
    assert.equal(collectStaticDistClosure('index.js').has('drafts.js'), false, 'drafts.js excluded from index.js');
    assert.match(readFileSync(resolve(WB_UI, 'dist/shell.js'), 'utf8'), /import\(['"]\.\/drafts\.js['"]\)/);

    const wbOnly = pages.buildWorkbenchPageRegistry([pages.SETTINGS_PAGE_DESCRIPTOR, pages.DRAFTS_PAGE_DESCRIPTOR]);
    assert.equal(pages.DRAFTS_PAGE_DESCRIPTOR.nav, 'none');
    assert.equal(pages.DRAFTS_PAGE_DESCRIPTOR.navOrder, 22);
    assert.equal(pages.DRAFTS_PAGE_DESCRIPTOR.defaultPriority, 999);
    assert.equal(pages.hasOnlySettingsPage(wbOnly), true);
    assert.equal(pages.resolveDefaultPageId(wbOnly), 'settings');
    assert.equal(pages.resolveDefaultPageId(wbOnly, 'drafts'), 'drafts');
    assert.equal(pages.resolveActiveRoutePage(wbOnly, 'drafts')?.id, 'drafts');
    assert.deepEqual(wbOnly.orderedNavPages.map((p) => p.id), ['settings']);

    const peer = pages.normalizeWorkbenchPageInput({
      id: 'notes', plugin: 'notes', title: 'Notes', icon: 'file', nav: 'none', defaultPriority: 999, widget: 'notes.main',
    })!;
    const withPeer = pages.buildWorkbenchPageRegistry([pages.SETTINGS_PAGE_DESCRIPTOR, pages.DRAFTS_PAGE_DESCRIPTOR, peer]);
    assert.equal(pages.hasOnlySettingsPage(withPeer), false);
    assert.equal(pages.resolveDefaultPageId(withPeer), 'notes');

    const first = pages.normalizeWorkbenchPageInput({
      id: 'stream', plugin: 'comm', title: 'Stream', icon: 'message-circle', nav: 'primary', navOrder: 20, defaultPriority: 10, widget: 'comm.feed',
    })!;
    const dyn = pages.normalizeWorkbenchPageInput({
      id: 'memo', plugin: 'memo', title: 'Memo', icon: 'file', nav: 'primary', navOrder: 25, defaultPriority: 60, widget: 'memo.main',
    })!;
    const next = pages.normalizeWorkbenchPageInput({
      id: 'board', plugin: 'work', title: 'Board', icon: 'check-square', nav: 'primary', navOrder: 30, defaultPriority: 20, widget: 'work.list',
    })!;
    const ordered = pages.buildWorkbenchPageRegistry([pages.SETTINGS_PAGE_DESCRIPTOR, pages.DRAFTS_PAGE_DESCRIPTOR, next, dyn, first]);
    assert.deepEqual(ordered.orderedNavPages.map((p) => p.id), ['stream', 'memo', 'board', 'settings']);
    assert.equal(pages.resolveDefaultPageId(ordered), 'stream');
  });

  it('2. normalizes & sanitizes OmniboxDraft.origin (rejecting drafts/reserved/proto/external URLs) and preserves legacy + attachment-only records', async () => {
    const omni = await import('../omnibox.ts');
    const legacy = omni.normalizeDraft({ text: 'hello', attachments: [], selectionStart: 2, selectionEnd: 4, updatedMs: 50 });
    assert.ok(legacy);
    assert.equal(legacy.origin, undefined);
    assert.equal(legacy.selectionStart, 2);
    assert.equal(legacy.selectionEnd, 4);

    const rawParams = JSON.parse(
      '{"__proto__":"polluted","constructor":"bad","prototype":"bad","view":"other","layout":"x","token":"sec",'
      + '"channel":"imp::flywheel","thread":"msg-42","q":"#waiting:me","change":"patch:abc",'
      + '"u1":"https://evil.example/x","u2":"//evil.example","u3":"javascript:alert(1)","u4":"data:text/html,x",'
      + '"ctrl":"a\\u0000b","extra":"keep"}',
    ) as Record<string, string>;
    const norm = omni.normalizeDraft({
      text: '',
      attachments: [{ blobId: 'a'.repeat(64), name: 'shot.png', mime: 'image/png', size: 128 }],
      selectionStart: 0,
      selectionEnd: 0,
      updatedMs: 100,
      origin: {
        view: 'stream',
        params: rawParams,
        chipDismissedToOmni: true,
        viewLabel: 'Stream',
        contextLabel: 'imp::flywheel · 42',
        targetLabel: 'imp::flywheel',
      },
    });
    assert.ok(norm?.origin);
    assert.equal(Object.getPrototypeOf(norm.origin.params), null);
    assert.deepEqual(
      { ...norm.origin.params },
      { channel: 'imp::flywheel', thread: 'msg-42', q: '#waiting:me', change: 'patch:abc', extra: 'keep' },
    );
    assert.equal(norm.origin.chipDismissedToOmni, true);
    assert.equal(norm.origin.viewLabel, 'Stream');
    assert.equal(norm.origin.contextLabel, 'imp::flywheel · 42');
    assert.equal(norm.origin.targetLabel, 'imp::flywheel');

    const scoped = omni.normalizeDraftOrigin(norm.origin, new Set(['channel', 'thread']));
    assert.deepEqual({ ...scoped?.params }, { channel: 'imp::flywheel', thread: 'msg-42' });

    assert.equal(omni.normalizeDraftOrigin({ view: 'drafts', params: {} }), undefined);
    assert.equal(omni.normalizeDraftOrigin({ view: 'https://evil.example', params: {} }), undefined);
    assert.equal(omni.normalizeDraftOrigin({ view: '../bad', params: {} }), undefined);

    const merged = omni.mergeRestoredDraft(norm, 'retry body', [], 200);
    assert.equal(merged.text, 'retry body');
    assert.equal(merged.origin?.view, 'stream');
    assert.equal(merged.origin?.chipDismissedToOmni, true);
  });

  it('3. DraftStore emits reactive subscriptions, excludes FEEDBACK_DRAFT_KEY & transient/plugin keys, fences clearMemory without wiping IDB, and partitions BroadcastChannel', async () => {
    const omni = await import('../omnibox.ts');
    const { FEEDBACK_DRAFT_KEY } = await import('../offline_cache.ts');
    const saved: Array<Record<string, unknown>> = [];
    let remoteFn: ((k: string, d: import('../omnibox.ts').OmniboxDraft | null) => void) | null = null;
    let resolveAsync!: (v: Record<string, import('../omnibox.ts').OmniboxDraft>) => void;
    const store = omni.createDraftStore(
      {
        loadSync: () => ({
          [FEEDBACK_DRAFT_KEY]: { text: 'fb leak', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 1 },
        }),
        save: (m) => { saved.push({ ...m }); },
        loadAsync: () => new Promise((r) => { resolveAsync = r; }),
        onRemote: (fn) => { remoteFn = fn; return () => { remoteFn = null; }; },
      },
      { debounceMs: 500 },
    );

    const events: string[] = [];
    const unsub = store.subscribe((reason) => events.push(reason));
    assert.equal(Object.keys(store.snapshot()).length, 0);

    store.set(FEEDBACK_DRAFT_KEY, { text: 'nope', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 2 });
    assert.equal(events.length, 0);

    store.set('omni', { text: 'main note', attachments: [], selectionStart: 4, selectionEnd: 4, updatedMs: 10 });
    store.set('channel:ops', { text: 'ops note', attachments: [], selectionStart: 0, selectionEnd: 3, updatedMs: 20 });
    store.set('thread:m1', { text: '/settings', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 30 });
    store.set('thread:m2', { text: '>ops', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 31 });
    store.set('thread:m3', { text: '?find', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 32 });
    store.set('thread:m4', { text: '#unread', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 33 });
    store.set('thread:m5', { text: '# Heading prose', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 34 });
    store.set('task:t1', {
      text: '',
      attachments: [{ blobId: 'b'.repeat(64), name: 'log.txt', mime: 'text/plain', size: 10 }],
      selectionStart: 0,
      selectionEnd: 0,
      updatedMs: 40,
    });
    store.set('plugin:scratch', { text: '{"split":[]}', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 50 });

    assert.equal(omni.countOmniboxDrafts(store.snapshot()), 4);
    assert.equal(omni.isOmniboxDraftKey('omni'), true);
    assert.equal(omni.isOmniboxDraftKey('omni:board'), true);
    assert.equal(omni.isOmniboxDraftKey('channel:ops'), true);
    assert.equal(omni.isOmniboxDraftKey('thread:m1'), true);
    assert.equal(omni.isOmniboxDraftKey('task:t1'), true);
    assert.equal(omni.isOmniboxDraftKey(FEEDBACK_DRAFT_KEY), false);
    assert.equal(omni.isOmniboxDraftKey('plugin:scratch'), false);
    assert.equal(omni.isOmniboxDraftKey('diff:cl-1'), false);

    remoteFn?.('thread:m6', omni.normalizeDraft({ text: 'from tab 2', attachments: [], selectionStart: 1, selectionEnd: 1, updatedMs: 60 }));
    assert.equal(omni.countOmniboxDrafts(store.snapshot()), 5);
    remoteFn?.(FEEDBACK_DRAFT_KEY, omni.normalizeDraft({ text: 'fb', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 70 }));
    assert.equal(store.get(FEEDBACK_DRAFT_KEY).text, '');

    store.flush();
    const savesBeforeWipe = saved.length;
    assert.equal(savesBeforeWipe, 1);

    // Pending debounced edit + in-flight hydrateAsync must NOT flush or resurrect after clearMemory().
    store.set('omni', { text: 'unsaved before purge', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 80 });
    const hyd = store.hydrateAsync(() => null);
    store.clearMemory();
    assert.equal(Object.keys(store.snapshot()).length, 0);
    assert.equal(saved.length, savesBeforeWipe, 'clearMemory must not overwrite persisted IDB');
    assert.equal(events.at(-1), 'purge');
    resolveAsync({ omni: { text: 'stale pre-purge', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 999 } });
    await hyd;
    assert.equal(Object.keys(store.snapshot()).length, 0, 'stale hydrateAsync fenced after clearMemory');
    store.dispose();
    assert.equal(saved.length, savesBeforeWipe, 'dispose after clearMemory must not flush');
    unsub();

    // Partitioned BroadcastChannel names stay isolated across (instanceId, principalHash, storeId).
    const names: string[] = [];
    const mk = (instanceId: string, principalHash: string, storeId: string) =>
      omni.createBrowserDraftPersistence({
        instanceId,
        principalHash,
        storeId,
        channelFactory: (n) => { names.push(n); return null; },
      });
    mk('i1', 'p1', 's1');
    mk('i2', 'p1', 's1');
    mk('i1', 'p2', 's1');
    mk('i1', 'p1', 's2');
    assert.equal(new Set(names).size, 4);
  });

  it('4. resolves draft navigation generically from pageRegistry (origin, alias, chipDismissed, legacy, unavailable fallback) and sorts/filters rows', async () => {
    const pages = await import('../pages.ts');
    const omni = await import('../omnibox.ts');
    const draftsMod = await import('../drafts.ts');

    const stream = pages.normalizeWorkbenchPageInput({
      id: 'stream', plugin: 'comm', title: 'Stream', icon: 'message-circle',
      defaultPriority: 10, layout: 'split', widget: 'comm.feed', detailWidget: 'comm.thread',
      detailParam: 'thread', scopeParam: 'channel', params: ['channel', 'thread', 'q'],
      filterParams: ['q'],
    })!;
    const board = pages.normalizeWorkbenchPageInput({
      id: 'board', plugin: 'work', title: 'Board', icon: 'check-square',
      defaultPriority: 20, layout: 'split', widget: 'work.list', detailWidget: 'work.detail',
      detailParam: 'task', params: ['task', 'tab', 'status', 'q'],
      paramDefaults: { status: 'all' }, filterParams: ['tab', 'status', 'q'],
      aliases: [{ id: 'backlog', params: { tab: 'backlog' } }],
    })!;
    const reg = pages.buildWorkbenchPageRegistry([pages.SETTINGS_PAGE_DESCRIPTOR, pages.DRAFTS_PAGE_DESCRIPTOR, stream, board]);
    const comp = { pageId: 'stream', detailParam: 'thread' };

    // Exact origin + chipDismissedToOmni + strips disallowed params.
    const dismissed = omni.normalizeDraft({
      text: 'root while reading', attachments: [], selectionStart: 1, selectionEnd: 5, updatedMs: 300,
      origin: { view: 'stream', params: { channel: 'ops', thread: 'msg-9', unknown: 'drop', token: 'drop' }, chipDismissedToOmni: true },
    })!;
    const nav1 = draftsMod.resolveDraftNavigation('channel:ops', dismissed, reg, { composerTarget: comp });
    assert.equal(nav1.fallback, false);
    assert.equal(nav1.chipDismissed, true);
    assert.equal(nav1.uncollapseDetail, true);
    assert.deepEqual(nav1.patch, { view: 'stream', channel: 'ops', thread: 'msg-9', q: '' });

    // Cross-page omni draft on board clears lingering composer thread and resets composer scope to default.
    const onBoard = omni.normalizeDraft({
      text: 'from board', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 200,
      origin: { view: 'backlog', params: { status: 'open' }, viewLabel: 'Board', contextLabel: 'backlog' },
    })!;
    const nav2 = draftsMod.resolveDraftNavigation('omni', onBoard, reg, { composerTarget: comp });
    assert.equal(nav2.fallback, false);
    assert.equal(nav2.chipDismissed, false);
    assert.deepEqual(nav2.patch, { view: 'board', task: '', tab: 'backlog', status: 'open', q: '', thread: '', channel: '' });

    // Legacy origin-less thread, task, channel, and omni drafts.
    const mkLegacy = (text: string, updatedMs: number) =>
      omni.normalizeDraft({ text, attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs })!;
    assert.deepEqual(
      draftsMod.resolveDraftNavigation('thread:msg-7', mkLegacy('t', 100), reg, { composerTarget: comp }).patch,
      { view: 'stream', channel: '', thread: 'msg-7', q: '' },
    );
    assert.deepEqual(
      draftsMod.resolveDraftNavigation('task:tk-3', mkLegacy('k', 150), reg, { composerTarget: comp }).patch,
      { view: 'board', task: 'tk-3', tab: '', status: 'all', q: '', thread: '' },
    );
    assert.deepEqual(
      draftsMod.resolveDraftNavigation('channel:eng', mkLegacy('c', 120), reg, { composerTarget: comp }).patch,
      { view: 'stream', channel: 'eng', thread: '', q: '' },
    );
    assert.deepEqual(
      draftsMod.resolveDraftNavigation('omni', mkLegacy('o', 90), reg, { composerTarget: comp }).patch,
      { view: 'stream', channel: '', thread: '', q: '' },
    );

    // Disabled / missing originating plugin falls back cleanly to default view.
    const regNoBoard = pages.buildWorkbenchPageRegistry([pages.SETTINGS_PAGE_DESCRIPTOR, pages.DRAFTS_PAGE_DESCRIPTOR, stream]);
    const navMiss = draftsMod.resolveDraftNavigation('task:tk-3', onBoard, regNoBoard, { composerTarget: comp });
    assert.equal(navMiss.fallback, true);
    assert.equal(navMiss.missingLabel, 'Board');
    assert.equal(navMiss.patch.view, 'stream');

    // Most-recent-first projection, attachment-only preview, and query filtering.
    const attOnly = omni.normalizeDraft({
      text: '',
      attachments: [{ blobId: 'c'.repeat(64), name: 'diagram.png', mime: 'image/png', size: 42 }],
      selectionStart: 0, selectionEnd: 0, updatedMs: 500,
    })!;
    const rows = draftsMod.buildDraftRows(
      {
        'channel:ops': dismissed,
        omni: onBoard,
        'thread:msg-7': attOnly,
        'thread:cmd': mkLegacy('/help', 999),
        'other:raw': mkLegacy('ignored', 1000),
      },
      reg,
      { query: '', now: 1000 },
    );
    assert.deepEqual(rows.map((r) => r.key), ['thread:msg-7', 'channel:ops', 'omni']);
    assert.match(rows[0]!.preview, /diagram\.png/);
    assert.equal(rows[0]!.attachmentCount, 1);
    assert.equal(rows[1]!.targetLabel, 'ops');
    assert.match(rows[1]!.originLabel, /Stream/);

    const filtered = draftsMod.buildDraftRows(
      { 'channel:ops': dismissed, omni: onBoard, 'thread:msg-7': attOnly },
      reg,
      { query: 'diagram', now: 1000 },
    );
    assert.deepEqual(filtered.map((r) => r.key), ['thread:msg-7']);

    // [task-399] channelOverride persists/normalizes in DraftStore, drops malformed values, preserves on merge, and renders in buildDraftRows.
    const withOverride = omni.normalizeDraft({
      text: 'ship to plugin channel',
      attachments: [],
      selectionStart: 4,
      selectionEnd: 4,
      updatedMs: 600,
      channelOverride: ' >IMP::Flywheel ',
      origin: { view: 'board', params: { tab: 'backlog' }, viewLabel: 'Board', targetLabel: 'Omni' },
    })!;
    assert.equal(withOverride.channelOverride, 'imp::flywheel');
    const badOverride = omni.normalizeDraft({
      text: 'keep text', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 601, channelOverride: 'ops/bad',
    })!;
    assert.equal(badOverride.channelOverride, undefined);
    assert.equal(omni.normalizeDraft({
      text: '', attachments: [], selectionStart: 0, selectionEnd: 0, updatedMs: 602, channelOverride: 'ops',
    }), null, 'empty chip-only draft must not persist a ghost row');
    const mergedOv = omni.mergeRestoredDraft(onBoard, 'retry', [], 603, undefined, 'OPS');
    assert.equal(mergedOv.channelOverride, 'ops');
    const keptOv = omni.mergeRestoredDraft(withOverride, 'more', [], 604, undefined, 'main');
    assert.equal(keptOv.channelOverride, 'imp::flywheel');
    const ovRows = draftsMod.buildDraftRows({ omni: withOverride }, reg, { query: 'imp::flywheel', now: 1000 });
    assert.equal(ovRows.length, 1);
    assert.equal(ovRows[0]!.targetLabel, '> imp::flywheel');
    const ovNav = draftsMod.resolveDraftNavigation('omni', withOverride, reg, { composerTarget: comp });
    assert.equal(ovNav.patch.view, 'board');
    assert.equal(ovNav.patch['tab'], 'backlog');
  });

  it('5. projects drafts nav badge indicator (0/1/99/99+) via bottombar pageHooks and clears seeded badge cache cleanly (task-409)', async () => {
    const pages = await import('../pages.ts');
    const bb = await import('../bottombar.ts');
    const { computed, signal } = await import('@imp/core/reactive');
    const fmt = pages.formatDraftsNavIndicator;
    assert.equal(fmt(0), null);
    assert.equal(fmt(-3), null);
    assert.equal(fmt(Number.NaN), null);
    assert.deepEqual(fmt(1), { tone: 'accent', count: 1, cap: 99, tooltip: 'Drafts \u00b7 1 saved', ariaLabel: 'Drafts \u00b7 1 saved' });
    assert.deepEqual(fmt(142), { tone: 'accent', count: 142, cap: 99, tooltip: 'Drafts \u00b7 142 saved', ariaLabel: 'Drafts \u00b7 142 saved' });

    type Listener = (ev: Record<string, unknown>) => void;
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly listeners = new Map<string, Set<Listener>>();
      children: FakeEl[] = [];
      parentNode: FakeEl | null = null;
      id = '';
      className = '';
      type = '';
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
    }
    class FakeDoc {
      readonly documentElement = { dir: 'ltr' };
      readonly defaultView = { innerWidth: 1440, addEventListener() {} };
      activeElement: FakeEl | null = null;
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
    }
    const kv = new Map<string, string>();
    const storage = {
      getItem: (k: string) => kv.get(k) ?? null,
      setItem: (k: string, v: string) => { kv.set(k, v); },
      removeItem: (k: string) => { kv.delete(k); },
    } as unknown as Storage;
    const cacheKey = 'imp-ui-v2:badges:inst:alice:default';
    kv.set(cacheKey, JSON.stringify({ drafts: { text: '3', tone: 'accent', variant: 'solid' } }));

    const g = globalThis as Record<string, unknown>;
    const prevEl = g['HTMLElement'];
    const prevBtn = g['HTMLButtonElement'];
    g['HTMLElement'] = FakeEl;
    g['HTMLButtonElement'] = FakeEl;
    try {
      const doc = new FakeDoc();
      const count = signal(0);
      const settled = signal(false);
      const indicator = computed(() => fmt(count.value));
      const hooks = signal(new Map([[pages.DRAFTS_PAGE_ID, { id: pages.DRAFTS_PAGE_ID, indicator }]]));
      const ac = new AbortController();
      const navLayoutSig = signal<{ readonly pinned: readonly string[]; readonly unpinned: readonly string[] } | null>(null);
      const mounted = bb.mountWorkbenchBottombar(doc.createElement('div') as unknown as HTMLElement, {
        view: signal('drafts'),
        pages: signal([pages.SETTINGS_PAGE_DESCRIPTOR, pages.DRAFTS_PAGE_DESCRIPTOR]),
        navLayout: {
          layout: navLayoutSig,
          onSetPinned: () => true,
          onStep: () => true,
          onReorder: () => true,
          onReset: () => true,
        },
        pageHooks: hooks,
        pendingRestartCount: signal(0),
        keyboardOpen: signal(false),
        navigateView: () => {},
        dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as never,
        signal: ac.signal,
        badgeCache: { storage, key: cacheKey, settled },
      });
      const nav = mounted.navElement as unknown as FakeEl;
      assert.equal(nav.children.find((c) => c.dataset['slotId'] === 'drafts'), undefined, 'drafts omitted from default nav when unpinned');
      // Pinning drafts mounts its nav slot with seeded + live badge parity.
      navLayoutSig.value = { pinned: ['drafts', 'settings'], unpinned: [] };
      const btn = nav.children.find((c) => c.dataset['slotId'] === 'drafts')!;
      const badge = btn.children[0]!.children.find((c) => c.dataset['part'] === 'count')!;
      assert.equal(btn.getAttribute('aria-current'), 'page');
      assert.equal(badge.hidden, false, 'seeded badge renders before settle');
      assert.equal(badge.textContent, '3');

      // clearSeededBadges immediately hides an unsettled seeded pill and wipes L1 storage.
      mounted.clearSeededBadges();
      assert.equal(badge.hidden, true, 'seeded badge hidden immediately on clear');
      assert.equal(kv.has(cacheKey), false, 'L1 badge key removed');

      // Live updates (1, 99, 100 -> 99+, and 0 before settle) persist and drop cleanly from L1.
      count.value = 1;
      assert.equal(badge.hidden, false);
      assert.equal(badge.textContent, '1');
      assert.equal(btn.getAttribute('aria-label'), 'Drafts \u00b7 1 saved');
      count.value = 99;
      assert.equal(badge.textContent, '99');
      count.value = 100;
      assert.equal(badge.textContent, '99+');
      assert.equal(btn.getAttribute('aria-label'), 'Drafts \u00b7 100 saved');
      assert.match(kv.get(cacheKey) ?? '', /99\+/);
      count.value = 0;
      assert.equal(badge.hidden, true);
      assert.equal(btn.getAttribute('aria-label'), 'Drafts');
      assert.equal(kv.has(cacheKey), false, 'dropping to 0 before settle removes stale L1 badge');

      // Disabling after scope switch prevents writing a new principal/store count into the old key.
      count.value = 2;
      assert.equal(kv.has(cacheKey), true);
      mounted.clearSeededBadges({ disable: true });
      assert.equal(kv.has(cacheKey), false);
      count.value = 5;
      assert.equal(badge.textContent, '5');
      assert.equal(kv.has(cacheKey), false, 'disabled badge cache never writes back to old scope key');
      ac.abort();
    } finally {
      if (prevEl === undefined) delete g['HTMLElement']; else g['HTMLElement'] = prevEl;
      if (prevBtn === undefined) delete g['HTMLButtonElement']; else g['HTMLButtonElement'] = prevBtn;
    }
  });
});
