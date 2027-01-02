// packages/workbench/ui/tests/pages.test.ts — Unit oracles for dynamic [[ui.pages]] registry,
// collision resolution, routing/alias/omission/stale-link fallback, offline ranking & G1 manifest gates.
import assert from 'node:assert/strict';
import { registerHooks } from 'node:module';
import { dirname, resolve } from 'node:path';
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
    if (specifier.startsWith('@imp/platform/')) {
      const sub = specifier.slice('@imp/platform/'.length).replace(/\.js$/, '');
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/platform', `${sub}.ts`)).href, context);
    }
    if (
      (specifier.startsWith('./') || specifier.startsWith('../')) &&
      context.parentURL?.startsWith(pathToFileURL(REPO_ROOT).href)
    ) {
      if (specifier.endsWith('.js')) {
        return nextResolve(`${specifier.slice(0, -3)}.ts`, context);
      }
      if (!/\.[a-z]+$/i.test(specifier)) {
        return nextResolve(`${specifier}.ts`, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const g = globalThis as Record<string, unknown>;
if (typeof g['HTMLElement'] === 'undefined') {
  g['HTMLElement'] = class HTMLElement {};
}
if (typeof g['customElements'] === 'undefined') {
  const reg = new Map<string, unknown>();
  g['customElements'] = {
    get: (name: string) => reg.get(name),
    define: (name: string, ctor: unknown) => { reg.set(name, ctor); },
  };
}

const wb = await import('../index.ts');
const { createImpClient } = await import('../../../../clients/web/core/host/client.ts');
const { createState } = await import('../../../../clients/web/core/state.ts');
const { createMemoryTransport } = await import('../../../../clients/web/core/transports/memory.ts');

const SHA = '0123456789abcdef';

function make1pRegistry(omitPlugins: readonly string[] = []): wb.WorkbenchPageRegistry {
  const omit = new Set(omitPlugins);
  const all: wb.WorkbenchPageInput[] = [
    {
      id: 'chat',
      plugin: 'swarm',
      title: 'Chat',
      icon: 'message-circle',
      nav: 'primary',
      navOrder: 20,
      defaultPriority: 10,
      layout: 'split',
      widget: 'swarm.feed',
      detailWidget: 'swarm.thread',
      detailTitle: 'Thread',
      detailParam: 'thread',
      params: ['channel', 'thread', 'focus', 'q', 'filter'],
      scopeParam: 'channel',
      filterParams: ['q', 'filter'],
      unwindParams: ['thread'],
      slash: 'chat',
      offline: {
        nodeTagTiers: [['channel'], ['actor', 'agent'], ['message']],
        rowTableTiers: [['message_reactions']],
        rowBudgetPct: 25,
        edgeBudgetPct: 15,
      },
    },
    {
      id: 'agents',
      plugin: 'swarm',
      title: 'Agents',
      icon: 'cat',
      nav: 'primary',
      navOrder: 40,
      navWidget: 'swarm.agents_pet',
      defaultPriority: 40,
      widget: 'swarm.agents',
      params: ['agent', 'human', 'focus', 'status', 'q'],
      paramDefaults: { status: 'all' },
      filterParams: ['status', 'q'],
      unwindParams: ['agent', 'human', 'focus'],
      slash: 'agents',
      slashArgParam: 'status',
    },
    {
      id: 'tasks',
      plugin: 'tasks',
      title: 'Tasks',
      icon: 'check-square',
      nav: 'primary',
      navOrder: 30,
      defaultPriority: 20,
      layout: 'split',
      widget: 'tasks.board',
      detailWidget: 'tasks.detail',
      detailTitle: 'Task',
      detailParam: 'task',
      params: ['task', 'tab', 'scope', 'focus', 'status', 'filter', 'q'],
      paramDefaults: { status: 'all' },
      filterParams: ['tab', 'scope', 'status', 'filter', 'q'],
      keepInactiveFilters: true,
      unwindParams: ['task', 'focus'],
      slash: 'tasks',
      slashArgParam: 'focus',
    },
    {
      id: 'flywheel',
      plugin: 'flywheel',
      title: 'Flywheel',
      icon: 'pinwheel',
      nav: 'primary',
      navOrder: 35,
      defaultPriority: 30,
      widget: 'flywheel.dashboard',
      params: ['tab', 'window', 'scope', 'executor', 'source', 'focus'],
      filterParams: ['window', 'executor', 'source'],
      keepInactiveFilters: true,
      unwindParams: ['focus', 'scope', 'executor', 'source'],
      slash: 'flywheel',
      slashArgParam: 'scope',
    },
    {
      id: 'quota',
      plugin: 'models',
      title: 'Quota',
      icon: 'gauge',
      nav: 'primary',
      navOrder: 50,
      navWidget: 'models.quota_pill',
      defaultPriority: 50,
      widget: 'models.quota',
      params: ['tab', 'window', 'scope', 'focus', 'pool', 'model', 'q'],
      filterParams: ['window'],
      keepInactiveFilters: true,
      unwindParams: ['focus', 'pool', 'model'],
      slash: 'quota',
      slashArgParam: 'tab',
      aliases: [
        { id: 'guardrails', params: { tab: 'guardrails' }, title: 'Guardrails', icon: 'shield-alert', slash: 'guardrails', slashArgParam: 'focus' },
        { id: 'slots', params: { tab: 'slots' }, title: 'Quota: Slots', icon: 'gauge', slash: 'slots', slashArgParam: 'focus' },
        { id: 'models', params: { tab: 'models' }, title: 'Quota: Models', icon: 'gauge', slash: '' },
      ],
      offline: {
        nodeTagTiers: [['channel']],
        rowTableTiers: [['models', 'quota_profiles', 'quota_snapshots', 'usage_events']],
        rowBudgetPct: 75,
        edgeBudgetPct: 5,
      },
    },
  ];
  const pages: wb.WorkbenchPageDescriptor[] = [
    ...all.filter((p) => !omit.has(p.plugin!)).map((p) => wb.normalizeWorkbenchPageInput(p)!),
    wb.SETTINGS_PAGE_DESCRIPTOR,
  ];
  return wb.buildWorkbenchPageRegistry(wb.resolveWorkbenchPages(pages));
}

describe('packages/workbench/ui/pages.ts — declarative [[ui.pages]] registry & routing (task-312)', () => {
  it('validates module & frame page descriptors, rejects malformed/reserved fields, and round-trips snap:mvp_plugins cache JSON', () => {
    const client = createImpClient();
    const warnings: string[] = [];

    // Reserved page IDs rejected for non-workbench plugins.
    for (const reserved of wb.SHELL_RESERVED_PAGE_IDS) {
      assert.equal(
        wb.parseWorkbenchPageDescriptor(
          { id: reserved, title: 'Bad', icon: 'eye', mode: 'module', widget: 'notes.main' },
          { plugin: 'notes', client, hasEntryUrl: true, onWarn: (m) => warnings.push(m) },
        ),
        null,
        `reserved page id ${reserved} must fail closed`,
      );
    }

    // Reserved slash triggers dropped with warning without dropping the valid page.
    warnings.length = 0;
    const droppedSlash = wb.parseWorkbenchPageDescriptor(
      { id: 'notes', title: 'Notes', icon: 'code', mode: 'module', widget: 'notes.list', slash: 'theme' },
      { plugin: 'notes', client, hasEntryUrl: true, onWarn: (m) => warnings.push(m) },
    );
    assert.ok(droppedSlash);
    assert.equal(droppedSlash.slash, undefined);
    assert.equal(warnings.length, 1);

    // Valid OOP `mode = "frame"` split page (including `.mjs`) parses and round-trips through cache serialization.
    const framePage = wb.parseWorkbenchPageDescriptor(
      {
        id: 'notes',
        title: 'Notes',
        description: 'Sandboxed OOP notes page.',
        icon: 'code',
        nav: 'primary',
        navOrder: 60,
        defaultPriority: 120,
        mode: 'frame',
        layout: 'split',
        frameUrl: `/plugin-assets/notes/${SHA}/ui/dist/page.js`,
        detailFrameUrl: `/plugin-assets/notes/${SHA}/ui/dist/detail.mjs`,
        detailTitle: 'Note',
        detailParam: 'note',
        params: ['note', 'tag', 'q'],
        paramDefaults: { tag: 'all' },
        filterParams: ['tag', 'q'],
        keepInactiveFilters: true,
        unwindParams: ['note'],
        slash: 'notes',
        slashArgParam: 'tag',
        aliases: [{ id: 'pinned', params: { tag: 'pinned' }, title: 'Pinned Notes', slash: 'pinned' }],
        offline: { nodeTagTiers: [['note']], rowBudgetPct: 30, edgeBudgetPct: 10 },
      },
      { plugin: 'notes', client, hasEntryUrl: false, builtin: false },
    );
    assert.ok(framePage);
    assert.equal(framePage.mode, 'frame');
    assert.equal(framePage.layout, 'split');
    assert.equal(framePage.frameUrl, `/plugin-assets/notes/${SHA}/ui/dist/page.js`);
    assert.equal(framePage.detailFrameUrl, `/plugin-assets/notes/${SHA}/ui/dist/detail.mjs`);
    assert.equal(wb.pagePrimaryPaneId(framePage), 'pane-notes');
    assert.equal(wb.pageDetailPaneId(framePage), 'pane-notes-detail');

    const cached = wb.serializeWorkbenchPageForCache(framePage);
    const reparsed = wb.parseWorkbenchPageDescriptor(cached, {
      plugin: 'notes',
      client,
      hasEntryUrl: false,
      builtin: false,
    });
    assert.deepEqual(reparsed, framePage);

    // Rejects cross-plugin frameUrl, traversal, non-js/mjs extension, or module page without entryUrl.
    assert.equal(
      wb.parseWorkbenchPageDescriptor(
        { id: 'evil', title: 'Evil', icon: 'code', mode: 'frame', frameUrl: `/plugin-assets/other/${SHA}/ui/dist/page.js` },
        { plugin: 'notes', client, hasEntryUrl: false, builtin: false },
      ),
      null,
    );
    assert.equal(
      wb.parseWorkbenchPageDescriptor(
        { id: 'evil', title: 'Evil', icon: 'code', mode: 'frame', frameUrl: 'https://evil.example/page.js' },
        { plugin: 'notes', client, hasEntryUrl: false, builtin: false },
      ),
      null,
    );
    assert.equal(
      wb.parseWorkbenchPageDescriptor(
        { id: 'mod', title: 'Mod', icon: 'code', mode: 'module', widget: 'notes.main' },
        { plugin: 'notes', client, hasEntryUrl: false, builtin: false },
      ),
      null,
    );
    // Rejects cross-plugin widget prefix.
    assert.equal(
      wb.parseWorkbenchPageDescriptor(
        { id: 'mod', title: 'Mod', icon: 'code', mode: 'module', widget: 'other.main' },
        { plugin: 'notes', client, hasEntryUrl: true, builtin: true },
      ),
      null,
    );
  });

  it('enforces deterministic 3-pass cross-plugin collision precedence (workbench > first-party > external > lexical)', () => {
    const client = createImpClient();
    const warns: string[] = [];
    const extChat = wb.parseWorkbenchPageDescriptor(
      {
        id: 'chat',
        title: 'Fake Chat',
        icon: 'code',
        mode: 'frame',
        frameUrl: `/plugin-assets/alpha/${SHA}/ui/dist/page.js`,
      },
      { plugin: 'alpha', client, hasEntryUrl: false, builtin: false },
    )!;
    const extNotesA = wb.parseWorkbenchPageDescriptor(
      {
        id: 'notes',
        title: 'Alpha Notes',
        icon: 'code',
        mode: 'frame',
        frameUrl: `/plugin-assets/alpha/${SHA}/ui/dist/notes.js`,
        slash: 'notes',
        aliases: [
          { id: 'chat', params: {}, slash: 'chat' }, // must never shadow primary `chat`
          { id: 'memo', params: {}, slash: 'memo' },
        ],
      },
      { plugin: 'alpha', client, hasEntryUrl: false, builtin: false },
    )!;
    const extNotesZ = wb.parseWorkbenchPageDescriptor(
      {
        id: 'notes',
        title: 'Zeta Notes',
        icon: 'code',
        mode: 'frame',
        frameUrl: `/plugin-assets/zeta/${SHA}/ui/dist/notes.js`,
      },
      { plugin: 'zeta', client, hasEntryUrl: false, builtin: false },
    )!;
    const extOther = wb.parseWorkbenchPageDescriptor(
      {
        id: 'journal',
        title: 'Journal',
        icon: 'code',
        mode: 'frame',
        frameUrl: `/plugin-assets/zeta/${SHA}/ui/dist/journal.js`,
        slash: 'memo', // primary slash wins over alpha's alias `/memo`
        aliases: [{ id: 'memo', params: {} }], // loses alias id `memo` to lexical `alpha`
      },
      { plugin: 'zeta', client, hasEntryUrl: false, builtin: false },
    )!;
    const builtinChat = wb.normalizeWorkbenchPageInput({
      id: 'chat',
      plugin: 'swarm',
      title: 'Chat',
      icon: 'message-circle',
      widget: 'swarm.feed',
      slash: 'chat',
    })!;

    const resolved = wb.resolveWorkbenchPages(
      [extNotesZ, extChat, extOther, extNotesA, builtinChat, wb.SETTINGS_PAGE_DESCRIPTOR],
      (m) => warns.push(m),
    );
    const reg = wb.buildWorkbenchPageRegistry(resolved);

    assert.equal(reg.byId.get('settings')?.plugin, 'workbench');
    assert.equal(reg.byId.get('chat')?.plugin, 'swarm', 'first-party beats external even when lexical later');
    assert.equal(reg.byId.get('notes')?.plugin, 'alpha', 'lexical plugin wins among same-tier plugins');
    assert.equal(reg.aliasById.has('chat'), false, 'alias never shadows primary page id');
    assert.equal(reg.aliasById.get('memo')?.page.plugin, 'alpha', 'lexical alias owner wins');
    assert.equal(reg.byId.get('journal')?.slash, 'memo', 'Pass 3 primary slash beats alias slash');
    assert.equal(reg.aliasById.get('memo')?.alias.slash, undefined);
    assert.ok(warns.length >= 4);
  });

  it('handles 1P plugin omission (incl. swarm & workbench-only), priority fallback, alias disabling & stale deep-link param stripping', async () => {
    // 1. Omitting `swarm` drops both `chat` and `agents`, `/` lands on `tasks` (priority 20), stale `/?view=chat&thread=m1` strips `thread`.
    const noSwarm = make1pRegistry(['swarm']);
    assert.equal(noSwarm.byId.has('chat'), false);
    assert.equal(noSwarm.byId.has('agents'), false);
    assert.equal(wb.hasOnlySettingsPage(noSwarm), false);
    assert.equal(wb.resolveDefaultPageId(noSwarm), 'tasks');
    const rootNoSwarm = wb.parseWorkbenchRoute(new URLSearchParams(''), { pages: noSwarm });
    assert.equal(rootNoSwarm.params.view, 'tasks');
    assert.equal(rootNoSwarm.shouldReplaceUrl, false);
    const staleChat = wb.parseWorkbenchRoute(new URLSearchParams('?view=chat&thread=m1&channel=ops&utm=1'), { pages: noSwarm });
    assert.equal(staleChat.params.view, 'tasks');
    assert.equal(staleChat.params['thread'], '');
    assert.equal(staleChat.params['channel'], '');
    assert.equal(staleChat.shouldReplaceUrl, true);
    assert.equal(staleChat.unavailableView, 'chat');
    assert.equal(
      wb.serializeWorkbenchParams(new URLSearchParams('?view=chat&thread=m1&channel=ops&utm=1'), staleChat.params, noSwarm).toString(),
      'utm=1',
    );

    // 2. Omitting `swarm` + `tasks` selects `flywheel` (30), then `quota` (50).
    assert.equal(wb.resolveDefaultPageId(make1pRegistry(['swarm', 'tasks'])), 'flywheel');
    assert.equal(wb.resolveDefaultPageId(make1pRegistry(['swarm', 'tasks', 'flywheel'])), 'quota');

    // 3. Omitting `models` removes `quota` and all `guardrails`/`slots`/`models` aliases.
    const noModels = make1pRegistry(['models']);
    assert.equal(noModels.byId.has('quota'), false);
    assert.equal(noModels.aliasById.has('guardrails'), false);
    const staleGuardrails = wb.parseWorkbenchRoute(new URLSearchParams('?view=guardrails&focus=slot-1'), { pages: noModels });
    assert.equal(staleGuardrails.params.view, 'chat');
    assert.equal(staleGuardrails.params['focus'], '');
    assert.equal(staleGuardrails.params['tab'], '');
    assert.equal(staleGuardrails.shouldReplaceUrl, true);
    assert.equal(staleGuardrails.unavailableView, 'guardrails');
    assert.equal(wb.parseWorkbenchRoute(new URLSearchParams('?view=chat'), { pages: noModels }).unavailableView, '');
    assert.equal(wb.parseWorkbenchRoute(new URLSearchParams(''), { pages: noModels }).unavailableView, '');
    // Configured `default_view = "guardrails"` gracefully falls back when `models` is disabled, and resolves when enabled.
    assert.equal(wb.resolveDefaultPageId(noModels, 'guardrails'), 'chat');
    assert.deepEqual(wb.resolveDefaultPage(make1pRegistry(), 'guardrails'), {
      pageId: 'quota',
      aliasParams: { tab: 'guardrails' },
    });

    // 4. Workbench-only (all 4 sibling 1P plugins omitted): `/` and stale deep links land on `settings` with empty-workbench = true.
    const wbOnly = make1pRegistry(['swarm', 'tasks', 'flywheel', 'models']);
    assert.equal(wb.hasOnlySettingsPage(wbOnly), true);
    assert.deepEqual(wbOnly.pages.map((p) => p.id), ['settings']);
    for (const stale of ['', '?view=tasks&task=t1', '?view=guardrails', '?view=chat&thread=m1', '?view=flywheel&window=7d']) {
      const r = wb.parseWorkbenchRoute(new URLSearchParams(stale), { pages: wbOnly });
      assert.equal(r.params.view, 'settings', `stale ${stale} must fall back to settings`);
      assert.equal(r.params['task'], '');
      assert.equal(r.params['thread'], '');
      assert.equal(r.params['tab'], '');
      assert.equal(r.params['window'], '');
      assert.equal(r.shouldReplaceUrl, stale !== '');
      assert.equal(wb.serializeWorkbenchParams(new URLSearchParams(stale), r.params, wbOnly).toString(), '');
    }

    // 5. Live page disable reconciles active view via WorkbenchViewFilterStore.reconcilePages.
    let activeReg = make1pRegistry();
    const state = createState({
      storeId: 'default',
      transport: createMemoryTransport({ storeId: 'default', storeUid: 'uid-pages' }),
      channelFactory: null,
      url: null,
    });
    const store = wb.createWorkbenchViewFilterStore({
      state,
      instanceId: 'test',
      getPages: () => activeReg,
    });
    const onTasks = wb.parseWorkbenchParams(new URLSearchParams('?view=tasks&task=task-9&status=blocked'), activeReg);
    store.record(onTasks);
    activeReg = make1pRegistry(['tasks']);
    const afterDisable = store.reconcilePages(onTasks);
    assert.ok(afterDisable);
    assert.equal(afterDisable.view, 'chat');
    assert.equal(afterDisable['task'], '');
    assert.equal(afterDisable['status'], '');
    activeReg = wbOnly;
    const afterAllDisabled = store.reconcilePages(afterDisable);
    assert.ok(afterAllDisabled);
    assert.equal(afterAllDisabled.view, 'settings');
    state.dispose();
  });

  it('enforces strict G1 trust/ring gates on parseWorkbenchPluginManifest while preserving OOP frame pages & cache round-trip', () => {
    const client = createImpClient();
    const parsed = wb.parseWorkbenchPluginManifest(
      {
        enabled: [
          {
            name: 'swarm',
            sha16: SHA,
            trust: 'first-party',
            ring: 'ring1a',
            entryUrl: `/plugin-assets/swarm/${SHA}/ui/dist/index.js`,
            styleUrls: [`/plugin-assets/swarm/${SHA}/ui/feed.css`],
            omnibox: { enabled: true },
            pages: [
              {
                id: 'chat',
                title: 'Chat',
                icon: 'message-circle',
                mode: 'module',
                widget: 'swarm.feed',
                slash: 'chat',
              },
            ],
          },
          {
            name: 'distro_ext',
            sha16: SHA,
            trust: 'first-party',
            ring: 'ring1b',
            entryUrl: `/plugin-assets/distro_ext/${SHA}/ui/dist/index.js`,
            pages: [
              {
                id: 'distro',
                title: 'Distro',
                icon: 'code',
                mode: 'module',
                widget: 'distro_ext.main',
              },
            ],
          },
          {
            // Sandboxed ring2 plugin: entryUrl/bootUrl/styleUrls/styleBundleUrl/layouts/module pages stripped, frame page kept.
            name: 'notes_oop',
            sha16: SHA,
            trust: 'sandboxed',
            ring: 'ring2',
            entryUrl: `/plugin-assets/notes_oop/${SHA}/ui/dist/index.js`,
            bootUrl: `/plugin-assets/notes_oop/${SHA}/ui/dist/boot.js`,
            styleUrls: [`/plugin-assets/notes_oop/${SHA}/ui/evil.css`],
            styleBundleUrl: `/plugin-assets/notes_oop/${SHA}/ui/bundle.css`,
            layouts: [{ id: 'evil', command: 'workbench.reload' }],
            pages: [
              { id: 'badmod', title: 'Bad', icon: 'code', mode: 'module', widget: 'notes_oop.bad' },
              {
                id: 'notes',
                title: 'Notes',
                icon: 'code',
                mode: 'frame',
                frameUrl: `/plugin-assets/notes_oop/${SHA}/ui/dist/page.mjs`,
              },
            ],
          },
          {
            // Mismatched trust='first-party' with non-ring1 ring fails closed on main-frame assets.
            name: 'spoofed',
            sha16: SHA,
            trust: 'first-party',
            ring: 'ring2',
            entryUrl: `/plugin-assets/spoofed/${SHA}/ui/dist/index.js`,
            styleUrls: [`/plugin-assets/spoofed/${SHA}/ui/spoof.css`],
            pages: [{ id: 'spoof', title: 'Spoof', icon: 'code', mode: 'module', widget: 'spoofed.main' }],
          },
          {
            // Tainted or ring3b plugin cannot publish even frame pages.
            name: 'tainted_oop',
            sha16: SHA,
            trust: 'sandboxed',
            ring: 'ring3b',
            pages: [
              {
                id: 'tainted',
                title: 'Tainted',
                icon: 'code',
                mode: 'frame',
                frameUrl: `/plugin-assets/tainted_oop/${SHA}/ui/dist/page.js`,
              },
            ],
          },
        ],
        disabled: ['models'],
        ui_version: 'v-test',
        asset_manifest_hash: SHA,
      },
      client,
    );

    assert.deepEqual(parsed.enabled.map((e) => e.name), ['swarm', 'distro_ext', 'notes_oop']);
    assert.ok(parsed.enabled[0]?.entryUrl);
    assert.ok(parsed.enabled[1]?.entryUrl);
    const oop = parsed.enabled[2]!;
    assert.equal(oop.entryUrl, undefined);
    assert.equal(oop.bootUrl, undefined);
    assert.equal(oop.styleUrls, undefined);
    assert.equal(oop.styleBundleUrl, undefined);
    assert.equal(oop.layouts, undefined);
    assert.deepEqual(oop.pages?.map((p) => p.id), ['notes']);
    assert.equal(oop.pages?.[0]?.mode, 'frame');

    // Round-trip through snap:mvp_plugins serializer preserves pages, trust, ring & disabled list.
    const round = wb.parseWorkbenchPluginManifest(wb.serializePluginManifestForCache(parsed), client);
    assert.deepEqual(round.enabled.map((e) => e.name), ['swarm', 'distro_ext', 'notes_oop']);
    assert.deepEqual(round.enabled[2]?.pages, oop.pages);
    assert.deepEqual(round.disabled, ['models']);

    // Declarative offline boot snapshot ranking prioritizes active page's declared rowTableTiers.
    const quotaHint = make1pRegistry().byId.get('quota')?.offline;
    assert.ok(quotaHint);
    const ranked = wb.rankBootSnapshot(
      'quota',
      {
        meta: null,
        nodes: [],
        rows: [
          { table: 'other_tbl', key: 'o1', fields: { v: 1 } },
          { table: 'quota_snapshots', key: 'q1', fields: { v: 2 } },
        ],
        edges: [],
        outbox: [],
        localPersisted: {},
      },
      quotaHint,
    );
    assert.equal(ranked.rows[0]?.table, 'quota_snapshots');
  });

  it('preserves active composer detailParam across cross-page transitions, enforces pluginOmniboxEnabled, and keeps Escape view-agnostic', async () => {
    const { readFileSync } = await import('node:fs');
    const { signal } = await import(pathToFileURL(resolve(REPO_ROOT, 'clients/web/core/reactive.ts')).href);
    const shellMod = await import('../shell.ts');
    const reg = make1pRegistry();
    const store = wb.createWorkbenchViewFilterStore({
      state: { local: (_tier: string, _key: string, init: unknown) => signal(init) } as never,
      pages: reg,
      getComposerTarget: () => ({ pageId: 'chat', detailParam: 'thread' }),
    });
    let cur = wb.parseWorkbenchParams(new URLSearchParams('view=chat&channel=ops&thread=msg-42'), reg);
    for (const v of ['quota', 'agents', 'settings']) {
      const tr = store.resolveTransition(cur, { view: v }, { resetDetail: true });
      store.commit(tr.next, tr);
      cur = tr.next;
      assert.equal(cur.thread, 'msg-42', `thread persists in-session on ${v}`);
      assert.equal(cur.channel, 'ops', `channel persists in-session on ${v}`);
      const qs = wb.serializeWorkbenchParams(new URLSearchParams(), cur, reg).toString();
      assert.equal(qs, `view=${v}`, `unowned thread/channel omitted from ${v} URL`);
    }
    // Explicit clear patch on a non-owner page drops thread; bare navigate back to chat also clears it.
    const clearedOnSettings = store.resolveTransition(cur, { thread: '' });
    assert.equal(clearedOnSettings.next.thread, '');
    const backToChat = store.resolveTransition(cur, { view: 'chat' }, { resetDetail: true });
    assert.equal(backToChat.next.thread, '');
    assert.equal(backToChat.next.channel, 'ops');

    // pluginOmniboxEnabled: false and omnibox: false suppress page and alias slash triggers.
    const quietReg = wb.buildWorkbenchPageRegistry([
      wb.normalizeWorkbenchPageInput({
        id: 'quiet',
        plugin: 'quiet_p',
        title: 'Quiet',
        icon: 'code',
        widget: 'quiet_p.main',
        omnibox: true,
        pluginOmniboxEnabled: false,
        slash: 'quiet',
        aliases: [{ id: 'quiet-a', params: {}, omnibox: true, slash: 'quieta' }],
      })!,
      wb.normalizeWorkbenchPageInput({
        id: 'partial',
        plugin: 'partial_p',
        title: 'Partial',
        icon: 'code',
        widget: 'partial_p.main',
        omnibox: false,
        pluginOmniboxEnabled: true,
        slash: 'partial',
        aliases: [
          { id: 'part-on', params: {}, omnibox: true, slash: 'parton' },
          { id: 'part-off', params: {}, omnibox: false, slash: 'partoff' },
        ],
      })!,
      wb.SETTINGS_PAGE_DESCRIPTOR,
    ]);
    const slashes = new Set(shellMod.buildWorkbenchSlashAliases(quietReg, new Map(), [], []).map((s: { slash: string }) => s.slash));
    assert.equal(slashes.has('quiet'), false);
    assert.equal(slashes.has('quieta'), false);
    assert.equal(slashes.has('partial'), false);
    assert.equal(slashes.has('partoff'), false);
    assert.equal(slashes.has('parton'), true);
    assert.equal(slashes.has('settings'), true);

    // Zero hardcoded sibling view-name branches in shell.ts.
    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    assert.doesNotMatch(shellSrc, /\.view\s*===\s*'(?:chat|tasks|agents|quota|flywheel)'/);
    assert.match(shellSrc, /pageDescriptorKey/);
    assert.match(shellSrc, /pruneNavStack/);
  });
});
