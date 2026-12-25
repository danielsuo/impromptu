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
  it('1. declares drafts page/block in plugin.toml, keeps default.layout.json & boot/index closures free of drafts.js, and keeps settings as workbench-only default', async () => {
    const pages = await import('../pages.ts');
    const toml = readFileSync(resolve(WB_UI, '../plugin.toml'), 'utf8');
    assert.match(toml, /kind = "workbench\.drafts"/);
    assert.match(toml, /id = "drafts"/);
    assert.match(toml, /slash = "drafts"/);
    assert.match(toml, /nav = "none"/);
    assert.match(toml, /widget = "workbench\.drafts"/);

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
    assert.ok(pages.DRAFTS_PAGE_DESCRIPTOR.defaultPriority < 1000);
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
  });
});
