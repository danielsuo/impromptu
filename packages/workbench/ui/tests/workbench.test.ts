// W2 (task-6135) Node unit & structural verification for packages/workbench/ui (`specs/workbench.md`).
// Covers: URL/deep-link parser & serializer, deterministic Omni/Thread target & per-target draft store + LRU + persistence,
// code-fence & inline-code @mention exclusion, offline FIFO message outbox with clientOpId deduplication, strict
// default keymap (Linux/Win Ctrl + macOS Cmd) + live [ui.shortcuts].bindings override/unbind/reset, topbar <=2 slot cap,
// settings search/modified filter + 6-layer provenance + shortcut extraction, secret scrubbing & sanitization, and static
// architectural hygiene (0 Shadow DOM, 0 innerHTML/eval/any/@ts-*, 0 cross-plugin imports, 0 raw CSS colors, 0 inline style attrs).

import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { existsSync, readFileSync, readdirSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { Dispatcher } from '@imp/core/dispatch';
import type { TopbarViewAction, TopbarViewTabs } from '../topbar';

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

const [
  keyMod,
  wbIndex,
  wbOmnibox,
  shellMod,
  feedbackMod,
  settingsMod,
] = await Promise.all([
  import('@imp/core/key'),
  import('../index.ts'),
  import('../omnibox.ts'),
  import('../shell.ts'),
  import('../feedback.ts'),
  import('../settings.ts'),
]);
const wb = { ...wbIndex, ...wbOmnibox };

const { createKeyEngine } = keyMod;

function makeField(
  overrides: Partial<import('../index.ts').SettingFieldView> & { path: string; key: string },
): import('../index.ts').SettingFieldView {
  return {
    owner: overrides.owner ?? { id: 'core:ui', kind: 'core' },
    title: overrides.title ?? overrides.key,
    description: overrides.description ?? '',
    control: overrides.control ?? 'string',
    schema: overrides.schema ?? { type: 'string' },
    defaultValue: overrides.defaultValue ?? null,
    effectiveValue: overrides.effectiveValue ?? null,
    source: overrides.source ?? 'default',
    modified: overrides.modified ?? false,
    locked: overrides.locked ?? false,
    reload: overrides.reload ?? 'hot',
    pendingRestart: overrides.pendingRestart ?? false,
    door: overrides.door ?? 'two-way',
    ...overrides,
  };
}

function makeSnapshot(
  sections: readonly import('../index.ts').SettingsSectionView[],
): import('../index.ts').SettingsSnapshot {
  return {
    file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'abc123def456', overrideCount: 0 },
    pendingRestartKeys: [],
    allowRestart: false,
    sections,
    unmodeledSections: [],
  };
}

function buildStandardTestPages(): wb.WorkbenchPageRegistry {
  const inputs: readonly wb.WorkbenchPageInput[] = [
    {
      id: 'chat',
      plugin: 'swarm',
      title: 'Chat',
      description: 'Open chronological Omni-Chat stream.',
      icon: 'message-circle',
      nav: 'primary',
      navOrder: 20,
      defaultPriority: 10,
      mode: 'module',
      layout: 'split',
      widget: 'swarm.feed',
      detailWidget: 'swarm.thread',
      detailTitle: 'Thread',
      detailParam: 'thread',
      params: ['channel', 'thread', 'focus', 'q', 'filter'],
      scopeParam: 'channel',
      filterParams: ['q', 'filter'],
      keepInactiveFilters: false,
      unwindParams: ['thread'],
      slash: 'chat',
      split: { ratios: [0.64, 0.36], minSizesPx: [360, 300], persistKey: 'swarm.chat.split', allowSwapFloat: true },
    },
    {
      id: 'tasks',
      plugin: 'tasks',
      title: 'Tasks',
      description: 'Open Tasks board.',
      icon: 'check-square',
      nav: 'primary',
      navOrder: 30,
      defaultPriority: 20,
      mode: 'module',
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
      split: { ratios: [0.58, 0.42], minSizesPx: [340, 320], persistKey: 'tasks.split', allowSwapFloat: false },
    },
    {
      id: 'flywheel',
      plugin: 'flywheel',
      title: 'Flywheel',
      description: 'Open Flywheel dashboard.',
      icon: 'pinwheel',
      nav: 'primary',
      navOrder: 35,
      defaultPriority: 30,
      mode: 'module',
      layout: 'pane',
      widget: 'flywheel.dashboard',
      params: ['tab', 'window', 'scope', 'executor', 'source', 'focus'],
      filterParams: ['window', 'executor', 'source'],
      keepInactiveFilters: true,
      unwindParams: ['focus', 'scope', 'executor', 'source'],
      slash: 'flywheel',
      slashArgParam: 'scope',
    },
    {
      id: 'agents',
      plugin: 'swarm',
      title: 'Agents',
      description: 'Open live Agents roster.',
      icon: 'cat',
      nav: 'primary',
      navOrder: 40,
      navWidget: 'swarm.agents_pet',
      defaultPriority: 40,
      mode: 'module',
      layout: 'split',
      widget: 'swarm.agents',
      detailWidget: 'swarm.agent_detail',
      detailTitle: 'Agent',
      detailParam: 'agent',
      params: ['agent', 'human', 'focus', 'status', 'q'],
      paramDefaults: { status: 'all' },
      filterParams: ['status', 'q'],
      keepInactiveFilters: false,
      unwindParams: ['human', 'agent', 'focus'],
      slash: 'agents',
      slashArgParam: 'status',
      split: { ratios: [0.6, 0.4], minSizesPx: [360, 320], persistKey: 'swarm.agents.split', allowSwapFloat: false },
    },
    {
      id: 'quota',
      plugin: 'models',
      title: 'Quota',
      description: 'Open Quota view.',
      icon: 'gauge',
      nav: 'primary',
      navOrder: 50,
      navWidget: 'models.quota_pill',
      defaultPriority: 50,
      mode: 'module',
      layout: 'split',
      widget: 'models.quota',
      detailWidget: 'models.quota_detail',
      detailTitle: 'Quota detail',
      detailParam: 'focus',
      params: ['tab', 'window', 'scope', 'focus', 'pool', 'model', 'q'],
      filterParams: ['window'],
      keepInactiveFilters: true,
      unwindParams: ['focus', 'pool', 'model'],
      slash: 'quota',
      slashArgParam: 'tab',
      split: { ratios: [0.6, 0.4], minSizesPx: [360, 320], persistKey: 'models.quota.split', allowSwapFloat: false },
      aliases: [
        { id: 'guardrails', params: { tab: 'guardrails' }, title: 'Guardrails', icon: 'shield-alert', slash: 'guardrails', slashArgParam: 'focus' },
        { id: 'slots', params: { tab: 'slots' }, title: 'Quota: Slots', icon: 'gauge', slash: 'slots', slashArgParam: 'focus' },
        { id: 'models', params: { tab: 'models' }, title: 'Quota: Models', icon: 'gauge', slash: '' },
      ],
    },
    wb.SETTINGS_PAGE_DESCRIPTOR,
  ];
  const resolved = wb.resolveWorkbenchPages(
    inputs.map((p) => ('builtin' in p ? (p as wb.WorkbenchPageDescriptor) : wb.normalizeWorkbenchPageInput(p)!)),
  );
  return wb.buildWorkbenchPageRegistry(resolved);
}

const TEST_PAGES = buildStandardTestPages();

describe('packages/workbench/ui — W2 unit & structural oracles', () => {
  it('1. parses & serializes normative WORKBENCH.md §1.2 & §7.2 dynamic deep-link URL params cleanly', () => {
    // Workbench-only (0 non-settings pages) defaults to `settings` and strips unowned params.
    const wbOnly = wb.parseWorkbenchParams(new URLSearchParams('?layout=mvp'));
    assert.deepEqual(wbOnly, wb.DEFAULT_WORKBENCH_PARAMS);
    assert.equal(wbOnly.view, 'settings');

    // Full first-party page registry picks `chat` (lowest defaultPriority = 10) for `/`.
    const def = wb.parseWorkbenchParams(new URLSearchParams('?layout=mvp'), TEST_PAGES);
    assert.equal(def.view, 'chat');
    assert.equal(def.thread, '');
    assert.equal(def.tab ?? '', '');
    assert.equal(def.window ?? '', '');

    // Bare ?view=quota leaves tab and window empty and strips unowned `channel` (owned by `chat`).
    const bareQuota = wb.parseWorkbenchParams(new URLSearchParams('?view=quota&channel=imp%3A%3Aflywheel'), TEST_PAGES);
    assert.equal(bareQuota.view, 'quota');
    assert.equal(bareQuota.tab, '');
    assert.equal(bareQuota.window, '');
    assert.equal(bareQuota.channel ?? '', '');
    assert.equal(wb.serializeWorkbenchParams(new URLSearchParams(), bareQuota, TEST_PAGES).toString(), 'view=quota');
    for (const explicitTab of ['models', 'all', 'slots', 'guardrails']) {
      const parsed = wb.parseWorkbenchParams(new URLSearchParams(`?view=quota&tab=${explicitTab}`), TEST_PAGES);
      assert.equal(parsed.tab, explicitTab);
      assert.equal(wb.serializeWorkbenchParams(new URLSearchParams(), parsed, TEST_PAGES).get('tab'), explicitTab);
    }
    for (const explicitWin of ['5m', '1h', '6h', '24h', '7d']) {
      const parsed = wb.parseWorkbenchParams(new URLSearchParams(`?view=quota&window=${explicitWin}`), TEST_PAGES);
      assert.equal(parsed.window, explicitWin);
      assert.equal(wb.serializeWorkbenchParams(new URLSearchParams(), parsed, TEST_PAGES).get('window'), explicitWin);
    }
    const clearedWin = wb.serializeWorkbenchParams(
      new URLSearchParams('view=quota&window=6h'),
      { ...bareQuota, window: '' },
      TEST_PAGES,
    );
    assert.equal(clearedWin.has('window'), false);

    const rich = wb.parseWorkbenchParams(
      new URLSearchParams(
        '?layout=mvp&view=settings&thread=msg-42&section=ui.shortcuts&q=theme&modified=1&tab=slots&window=24h&status=busy&focus=agent-1',
      ),
      TEST_PAGES,
    );
    assert.equal(rich.view, 'settings');
    assert.equal(rich.section, 'ui.shortcuts');
    assert.equal(rich.q, 'theme');
    assert.equal(rich.modified, '1');
    // Unowned sibling page params are stripped cleanly when landing on `settings`.
    assert.equal(rich.thread ?? '', '');
    assert.equal(rich.tab ?? '', '');
    assert.equal(rich.window ?? '', '');
    assert.equal(rich.status ?? '', '');
    assert.equal(rich.focus ?? '', '');
    assert.equal(rich.agent ?? '', '');

    // ?view=guardrails alias maps cleanly to view='quota', tab='guardrails' (task-6185).
    const gr = wb.parseWorkbenchParams(new URLSearchParams('?layout=mvp&view=guardrails&focus=slot:shared-1'), TEST_PAGES);
    assert.equal(gr.view, 'quota');
    assert.equal(gr.tab, 'guardrails');
    assert.equal(gr.focus, 'slot:shared-1');
    const grExplicit = wb.parseWorkbenchParams(new URLSearchParams('?view=quota&tab=guardrails&window=24h'), TEST_PAGES);
    assert.equal(grExplicit.view, 'quota');
    assert.equal(grExplicit.tab, 'guardrails');
    assert.equal(grExplicit.window, '24h');

    // ?view=agents&agent=<name> deep-link round-trips cleanly and omits empty agent (task-6315).
    const ad = wb.parseWorkbenchParams(new URLSearchParams('?view=agents&agent=worker1&status=working'), TEST_PAGES);
    const cf = wb.parseWorkbenchParams(new URLSearchParams('?q=%40worker&filter=unread,working'), TEST_PAGES);
    assert.equal(cf.q, '@worker');
    assert.equal(cf.filter, 'unread,working');
    assert.equal(wb.serializeWorkbenchParams(new URLSearchParams(), cf, TEST_PAGES).get('filter'), 'unread,working');
    assert.equal(wb.serializeWorkbenchParams(new URLSearchParams('filter=unread'), { ...cf, filter: '' }, TEST_PAGES).has('filter'), false);
    assert.equal(ad.view, 'agents');
    assert.equal(ad.agent, 'worker1');
    assert.equal(ad.status, 'working');
    const adSer = wb.serializeWorkbenchParams(new URLSearchParams(), ad, TEST_PAGES);
    assert.equal(adSer.get('view'), 'agents');
    assert.equal(adSer.get('agent'), 'worker1');
    assert.equal(adSer.get('status'), 'working');
    const adCleared = wb.serializeWorkbenchParams(adSer, { ...ad, agent: '' }, TEST_PAGES);
    assert.equal(adCleared.has('agent'), false);
    assert.equal(adCleared.get('status'), 'working');

    // ?view=agents&human=<id> deep-link round-trips cleanly and omits empty human (task-138).
    const hp = wb.parseWorkbenchParams(new URLSearchParams('?view=agents&human=alice'), TEST_PAGES);
    assert.equal(hp.view, 'agents');
    assert.equal(hp.human, 'alice');
    assert.equal(hp.agent, '');
    const hpSer = wb.serializeWorkbenchParams(new URLSearchParams(), hp, TEST_PAGES);
    assert.equal(hpSer.toString(), 'view=agents&human=alice');
    assert.equal(wb.serializeWorkbenchParams(hpSer, { ...hp, human: '' }, TEST_PAGES).has('human'), false);

    // Invalid view falls back to default (or configured default_view) without throwing.
    const bad = wb.parseWorkbenchParams(new URLSearchParams('?layout=mvp&view=channels'), TEST_PAGES);
    assert.equal(bad.view, 'chat');
    assert.equal(wb.parseWorkbenchParams(new URLSearchParams('?layout=mvp'), TEST_PAGES, 'quota').view, 'quota');
    assert.equal(wb.isWorkbenchViewId('chat', TEST_PAGES), true);
    assert.equal(wb.isWorkbenchViewId('tasks', TEST_PAGES), true);
    assert.equal(wb.isWorkbenchViewId('quota', TEST_PAGES), true);
    assert.equal(wb.isWorkbenchViewId('agents', TEST_PAGES), true);
    assert.equal(wb.isWorkbenchViewId('settings', TEST_PAGES), true);
    assert.equal(wb.isWorkbenchViewId('channels', TEST_PAGES), false);

    // Serializer strips stale `layout=mvp`, preserves unrelated query params, and omits default parameters for clean `/` URLs.
    const serDefault = wb.serializeWorkbenchParams(new URLSearchParams('layout=mvp'), def, TEST_PAGES);
    assert.equal(serDefault.toString(), '');
    const serClean = wb.serializeWorkbenchParams(new URLSearchParams(''), wb.DEFAULT_WORKBENCH_PARAMS);
    assert.equal(serClean.toString(), '');
    const serSettings = wb.serializeWorkbenchParams(
      new URLSearchParams('layout=mvp&utm=keep'),
      { view: 'settings', thread: 'msg-42', q: 'port', section: 'plugins' },
      TEST_PAGES,
    );
    const round = wb.parseWorkbenchParams(serSettings, TEST_PAGES);
    assert.equal(round.view, 'settings');
    assert.equal(round.thread ?? '', '');
    assert.equal(round.section, 'plugins');
    assert.equal(round.q, 'port');
    assert.equal(serSettings.get('layout'), null, 'stale layout=mvp must be stripped');
    assert.equal(serSettings.get('utm'), 'keep', 'unrelated query params must be preserved');
    const serGuardrails = wb.serializeWorkbenchParams(
      new URLSearchParams('layout=mvp'),
      { view: 'quota', tab: 'guardrails', window: '5m' },
      TEST_PAGES,
    );
    assert.equal(serGuardrails.toString(), 'view=quota&tab=guardrails&window=5m');
  });

  it('2. resolves deterministic Omni/Thread target & per-target DraftStore with 64-entry FIFO cap and reload persistence (§6.2 #3)', () => {
    // Pure target resolver takes the already view-scoped thread/task params and explicit chip dismissal.
    const omni = wb.resolveOmniboxTarget('', false);
    assert.deepEqual(omni, { kind: 'omni' });
    assert.equal(wb.targetKey(omni), 'omni');

    const t42 = wb.resolveOmniboxTarget('msg-42', false);
    assert.equal(t42.kind, 'thread');
    assert.equal(t42.threadId, 'msg-42');
    assert.equal(t42.shortId, '42');
    assert.deepEqual(wb.resolveOmniboxTarget('msg-42', true), { kind: 'omni' });
    assert.equal(wb.targetKey(t42), 'thread:msg-42');
    assert.equal(wb.formatThreadShortId('post-000042'), '42');
    assert.equal(wb.formatThreadShortId('msg-99'), '99');
    assert.equal(wb.THREAD_PLACEHOLDER, 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @');
    assert.ok(wb.THREAD_PLACEHOLDER.length <= 32 && !wb.THREAD_PLACEHOLDER.includes('\n'), 'thread placeholder must stay succinct single-line');

    // Backing persistence simulating localStorage across F5 reload.
    let stored: Record<string, import('../index.ts').OmniboxDraft> = {};
    const persistence: import('../index.ts').DraftPersistence = {
      loadSync: () => ({ ...stored }),
      save: (entries) => {
        stored = { ...entries };
      },
    };

    const drafts = wb.createDraftStore(persistence, { limit: wb.DEFAULT_DRAFT_LIMIT });
    // Type "A" in Omni -> open thread=msg-42 & type "B" -> dismiss × restores "A" -> append "+" -> reopen msg-42 restores "B"
    drafts.set('omni', { text: 'A', attachments: [], updatedMs: 100 });
    drafts.set('thread:msg-42', { text: 'B', attachments: [], updatedMs: 200 });
    assert.equal(drafts.get('thread:msg-42').text, 'B');
    assert.equal(drafts.get('omni').text, 'A');
    drafts.set('omni', { text: 'A+', attachments: [], updatedMs: 300 });
    assert.equal(drafts.get('thread:msg-42').text, 'B');
    assert.equal(drafts.get('omni').text, 'A+');
    drafts.dispose(); // flushes debounced persistence

    // Reload hydration preserves both exact drafts and never leaks between targets.
    const reloaded = wb.createDraftStore(persistence, { limit: wb.DEFAULT_DRAFT_LIMIT });
    assert.equal(reloaded.get('thread:msg-42').text, 'B');
    assert.equal(reloaded.get('omni').text, 'A+');
    assert.equal(reloaded.get('thread:msg-99').text, '');

    // Clearing submitted target removes only that target's draft.
    reloaded.clear('thread:msg-42');
    assert.equal(reloaded.get('thread:msg-42').text, '');
    assert.equal(reloaded.get('omni').text, 'A+');
    reloaded.dispose();

    // Strict bounded LRU cap when limit is exceeded.
    const memPersist: import('../index.ts').DraftPersistence = { loadSync: () => ({}), save: () => {} };
    const capped = wb.createDraftStore(memPersist, { limit: 3 });
    capped.set('thread:1', { text: 'd1', attachments: [], updatedMs: 10 });
    capped.set('thread:2', { text: 'd2', attachments: [], updatedMs: 20 });
    capped.set('thread:3', { text: 'd3', attachments: [], updatedMs: 30 });
    capped.set('thread:4', { text: 'd4', attachments: [], updatedMs: 40 });
    assert.equal(Object.keys(capped.snapshot()).length, 3);
    assert.equal(capped.get('thread:1').text, '');
    assert.equal(capped.get('thread:2').text, 'd2');
    assert.equal(capped.get('thread:3').text, 'd3');
    assert.equal(capped.get('thread:4').text, 'd4');
    capped.dispose();
  });

  it('3. excludes inline code, fenced code blocks, tilde fences & emails from @mention extraction (§6.2 #3)', () => {
    const sample = 'hi @alice and `@bob` in ```\n@carol\n```';
    assert.deepEqual(wb.extractMentions(sample), ['alice']);

    const complex = [
      '@lead check this with user@example.com and ``@inline_two `ticks` ``',
      '```ts',
      'const who = "@inside_backtick_fence";',
      '```',
      '~~~md',
      '@inside_tilde_fence',
      '~~~',
      'cc @worker-2, @alice, and (@role:lead)!',
    ].join('\n');
    const mentions = wb.extractMentions(complex);
    assert.ok(mentions.includes('lead'));
    assert.ok(mentions.includes('worker-2'));
    assert.ok(mentions.includes('alice'));
    assert.equal(mentions.includes('bob'), false);
    assert.equal(mentions.includes('carol'), false);
    assert.equal(mentions.includes('example'), false);
    assert.equal(mentions.includes('inline_two'), false);
    assert.equal(mentions.includes('inside_backtick_fence'), false);
    assert.equal(mentions.includes('inside_tilde_fence'), false);
    // Deduplicated: `alice` appears once.
    assert.equal(mentions.filter((m) => m === 'alice').length, 1);

    // Slash command parser distinguishes `/cmd args` from ordinary text.
    const slash = wb.parseSlashCommand('/settings theme');
    assert.deepEqual(slash, { name: 'settings', arg: 'theme', raw: '/settings' });
    assert.equal(wb.parseSlashCommand('hello /not-slash'), null);
  });

  it('3b. normalizes & deduplicates @mention principals, metadata, canonical icons & fetchBootstrap rows (task-6341)', async () => {
    const omni = await import('../omnibox.ts');
    for (const v of ['lead', '@lead', '@@lead', 'agent:lead', '@agent:lead', 'mention:lead', 'mention:@agent:lead']) {
      assert.deepEqual(omni.normalizeMentionPrincipal(v), { kind: 'agent', id: 'lead', token: 'lead' }, v);
    }
    for (const v of ['role:lead', '@role:lead', 'ROLE:Lead', 'mention:role:lead', 'agent:role:lead']) {
      assert.deepEqual(omni.normalizeMentionPrincipal(v), { kind: 'role', id: 'lead', token: 'role:lead' }, v);
    }
    assert.deepEqual(omni.normalizeMentionPrincipal('lead', 'role'), { kind: 'role', id: 'lead', token: 'role:lead' });
    for (const empty of ['', '  ', '@', 'agent:', 'role:', 'mention:@']) {
      assert.equal(omni.normalizeMentionPrincipal(empty), null, JSON.stringify(empty));
    }

    // Commutative best-metadata merge across variants.
    const pairA = [
      { id: 'lead', kind: 'agent', online: false, status: 'offline' },
      { id: '@agent:lead', kind: 'agent', role: 'lead', online: true, status: 'working' },
    ] as const;
    assert.deepEqual(omni.normalizeMentionCandidates(pairA), [
      { id: 'lead', kind: 'agent', role: 'lead', online: true, status: 'working' },
    ]);
    assert.deepEqual(omni.normalizeMentionCandidates([...pairA].reverse()), [
      { id: 'lead', kind: 'agent', role: 'lead', online: true, status: 'working' },
    ]);

    // Specific offline status beats generic bootstrap online default (no status).
    assert.deepEqual(
      omni.normalizeMentionCandidates([
        { id: 'agent:reviewer', kind: 'agent', online: true },
        { id: '@reviewer', kind: 'agent', role: 'reviewer', online: false, status: 'offline' },
        { id: 'reviewer', kind: 'role', online: false },
        { id: '@role:REVIEWER', kind: 'role', online: true },
      ]),
      [
        { id: 'reviewer', kind: 'agent', role: 'reviewer', online: false, status: 'offline' },
        { id: 'role:reviewer', kind: 'role', role: 'reviewer', online: true },
      ],
    );

    // Canonical omnibox item icons & labels; custom @ns:* preserved.
    assert.deepEqual(
      omni.normalizeMentionOmniboxItem({ id: 'x', label: '@agent:worker1', insertText: '@agent:worker1', icon: 'cat' }),
      { id: 'agent:worker1', label: '@worker1', insertText: '@worker1 ', category: 'Online', icon: 'bot' },
    );
    assert.deepEqual(
      omni.normalizeMentionOmniboxItem({ id: 'mention:role:lead', label: 'role:lead', icon: 'user' }),
      { id: 'role:lead', label: '@role:lead', insertText: '@role:lead ', category: 'Roles', icon: 'inbox' },
    );
    assert.deepEqual(
      omni.normalizeMentionOmniboxItem({ id: 'role:ops', label: 'ops', icon: 'user' }),
      { id: 'role:ops', label: '@role:ops', insertText: '@role:ops ', category: 'Roles', icon: 'inbox' },
    );
    assert.deepEqual(
      omni.normalizeMentionOmniboxItem({ id: 'human:alex', label: 'alex', icon: 'bot' }),
      { id: 'human:alex', label: '@alex', insertText: '@alex ', category: 'People', icon: 'user' },
    );
    assert.deepEqual(
      omni.normalizeMentionOmniboxItem({ id: 'note:1', label: '@@note:alpha', icon: 'file', category: 'Notes' }),
      { id: 'note:1', label: '@note:alpha', insertText: '@note:alpha ', icon: 'file', category: 'Notes' },
    );

    // fetchBootstrap skips deleted/human nodes, reads meta/tags, and collapses duplicate agent/role entries.
    const fakeFetch = (async () => new Response(JSON.stringify({
      Snapshot: {
        results: [{
          Nodes: [
            { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { meta: { status: 'working' } } },
            { id: 'lead', tags: ['actor', 'agent'], body: { status: 'offline' } },
            { id: '@agent:lead', tags: ['actor', 'agent'], body: {} },
            { id: 'agent:gone', tags: ['actor', 'agent', 'role:worker'], deleted: true, body: {} },
            { id: 'human:alex', tags: ['actor', 'human'], body: { name: 'alex' } },
            { id: 'agent:reviewer', tags: ['actor', 'agent', 'offline', 'role:Reviewer'], body: { meta: { role: 'Reviewer' } } },
          ],
        }],
      },
    }), { status: 200, headers: { 'content-type': 'application/json' } })) as unknown as typeof fetch;
    const boot = await wb.createHttpWorkbenchBackend(fakeFetch).fetchBootstrap({ includeMessages: false });
    assert.deepEqual(boot.mentions, [
      { id: 'lead', kind: 'agent', role: 'lead', online: true, status: 'working' },
      { id: 'reviewer', kind: 'agent', role: 'Reviewer', online: false },
      { id: 'role:lead', kind: 'role', role: 'lead', online: true },
      { id: 'role:reviewer', kind: 'role', role: 'reviewer', online: false },
    ]);
  });

  it('3c. resolves fallback parseFeedMessage authors from raw.owner and generic human placeholders (task-embed-channels-1)', async () => {
    // Agent, system, and store owners without body.author/from/created_by.
    assert.equal(
      wb.parseFeedMessage({ id: 'm-lead', owner: 'agent:lead', body: { body: 'Ready.' } })?.author,
      'lead',
    );
    assert.equal(
      wb.parseFeedMessage({ id: 'm-cron', owner: 'system:cron', body: { body: 'Tick.' } })?.author,
      'cron',
    );
    assert.equal(
      wb.parseFeedMessage({ id: 'm-store', owner: 'store', body: { body: 'Snapshot.' } })?.author,
      'store',
    );
    assert.equal(
      wb.parseFeedMessage({ id: 'm-store-ns', owner: 'store:compactor', body: { body: 'Compacted.' } })?.author,
      'compactor',
    );
    assert.equal(
      wb.parseFeedMessage({ id: 'm-str-1', owner: 'agent:lead', body: { body: '```ts', streaming: true } })?.streaming,
      true,
    );
    assert.equal(
      wb.parseFeedMessage({ id: 'm-str-2', owner: 'agent:lead', body: { body: 'Hi', status: 'streaming' } })?.streaming,
      true,
    );
    assert.equal(
      wb.parseFeedMessage({ id: 'm-str-3', owner: 'agent:lead', body: { body: 'Done', status: 'sent' } })?.streaming,
      undefined,
    );

    // Generic human placeholders map to viewer username when non-generic, else 'user' (never raw 'owner').
    for (const generic of ['human', 'owner', 'human:owner', 'local', 'user', 'you', 'human:user', 'human:local', 'human:you', '']) {
      assert.equal(
        wb.parseFeedMessage({ id: `m-g-${generic}`, owner: generic, body: { body: 'Hi' } })?.author,
        'user',
        `owner=${JSON.stringify(generic)} without viewer`,
      );
      assert.equal(
        wb.parseFeedMessage({ id: `m-gv-${generic}`, owner: generic, body: { body: 'Hi' } }, 'pat')?.author,
        'pat',
        `owner=${JSON.stringify(generic)} with viewer=pat`,
      );
      for (const genericViewer of ['human', 'owner', 'human:owner', 'local', 'user', 'you']) {
        assert.equal(
          wb.parseFeedMessage({ id: `m-gg-${generic}`, owner: generic, body: { body: 'Hi' } }, genericViewer)?.author,
          'user',
          `owner=${JSON.stringify(generic)} with generic viewer=${JSON.stringify(genericViewer)}`,
        );
      }
    }

    // Precedence: body.from > body.author > raw.created_by > raw.owner > 'user', preserving explicit human handles.
    assert.equal(
      wb.parseFeedMessage({ id: 'm-alice', owner: 'human:owner', body: { author: 'human:alice', body: 'Hello' } }, 'pat')?.author,
      'alice',
    );
    assert.equal(
      wb.parseFeedMessage({ id: 'm-from', owner: 'agent:lead', created_by: 'agent:worker1', body: { from: 'agent:reviewer', author: 'human:alice', body: 'LGTM' } })?.author,
      'reviewer',
    );
    assert.equal(
      wb.parseFeedMessage({ id: 'm-created-by', owner: 'human:owner', created_by: 'agent:lead', body: { body: 'Posted' } })?.author,
      'lead',
    );

    // fetchBootstrap forwards viewerUserName into parseFeedMessage for solo fallback hydration.
    const msgFetch = (async () => new Response(JSON.stringify({
      Snapshot: {
        results: [
          { Nodes: [] },
          {
            Nodes: [
              { id: 'n-1', owner: 'agent:lead', created_at: 10, body: { body: 'From lead' } },
              { id: 'n-2', owner: 'human:owner', created_at: 20, body: { body: 'From owner' } },
              { id: 'n-3', owner: 'human:owner', created_at: 30, body: { author: 'human:alice', body: 'From alice' } },
              { id: 'n-4', owner: 'system:cron', created_at: 40, body: { body: 'From cron' } },
            ],
          },
        ],
      },
    }), { status: 200, headers: { 'content-type': 'application/json' } })) as unknown as typeof fetch;
    const bootWithViewer = await wb.createHttpWorkbenchBackend(msgFetch).fetchBootstrap({
      includeMessages: true,
      viewerUserName: 'dana',
    });
    assert.deepEqual(bootWithViewer.messages.map((m) => m.author), ['lead', 'dana', 'alice', 'cron']);
    const bootNoViewer = await wb.createHttpWorkbenchBackend(msgFetch).fetchBootstrap({ includeMessages: true });
    assert.deepEqual(bootNoViewer.messages.map((m) => m.author), ['lead', 'user', 'alice', 'cron']);
  });

  it('4. replays offline FIFO reply.send via unified clients/web/core outbox with stable clientOpId and 0 duplicates (§6.2 #3)', async () => {
    const [{ createState }, { createMemoryTransport }] = await Promise.all([
      import('@imp/core/state'),
      import('@imp/core/transports/memory'),
    ]);
    let saved: readonly import('@imp/core/state').OutboxEntry[] = [];
    const makeStorage = (): import('@imp/core/state').StateStorage => ({
      load: async () => ({
        meta: null,
        nodes: [],
        rows: [],
        edges: [],
        outbox: structuredClone([...saved]),
        localPersisted: {},
      }),
      loadOutbox: async () => structuredClone([...saved]),
      saveCheckpoint: async () => {},
      saveOutbox: async (entries) => { saved = structuredClone([...entries]); },
      saveLocal: async () => {},
      clearRemoteCache: async () => {},
      purge: async () => { saved = []; },
      close: () => {},
    });

    let online = false;
    let commitAttempts = 0;
    const committed: Array<{ clientOpId: string; text: string; threadId: string | null }> = [];
    const seenIds = new Set<string>();
    const commit = async (rec: import('../index.ts').OutboxRecord): Promise<import('../index.ts').CommitReplyOutcome> => {
      commitAttempts++;
      if (!online) return { ok: false, retryable: true, status: 503, message: 'offline' };
      if (!seenIds.has(rec.clientOpId)) {
        seenIds.add(rec.clientOpId);
        committed.push({
          clientOpId: rec.clientOpId,
          text: rec.body,
          threadId: rec.target.kind === 'thread' ? rec.target.threadId : null,
        });
      }
      return { ok: true, messageId: `msg-${committed.length}` };
    };

    const tr1 = createMemoryTransport();
    tr1.setFaults({ offline: true });
    const st1 = createState({
      storeId: 'default',
      instanceId: 'inst_wb_t4',
      principalHash: 'p4',
      transport: tr1,
      storage: makeStorage(),
      channelFactory: null,
      retryBaseMs: 10,
    });
    st1.registerActionExecutor(
      wb.ACTION_REPLY_SEND,
      wb.createReplySendExecutor({ commit, getLastSeq: () => st1.sync.peek().lastSeq }),
    );
    await st1.ready;
    await wb.enqueueReplySend(st1, {
      clientOpId: 'op-1',
      target: { kind: 'omni' },
      body: 'first offline',
      mentions: [],
      attachments: [],
    });
    await wb.enqueueReplySend(st1, {
      clientOpId: 'op-2',
      target: { kind: 'thread', threadId: 'msg-42', shortId: '42' },
      body: 'second offline',
      mentions: ['alice'],
      attachments: [],
    });
    assert.deepEqual(
      wb.projectReplyOutbox(st1.outbox.value).map((r) => r.clientOpId),
      ['op-1', 'op-2'],
    );

    // Offline phase suppresses drain/retry and retains FIFO persistence.
    await new Promise((r) => setTimeout(r, 35));
    st1.retryNow();
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(commitAttempts, 0);
    assert.equal(committed.length, 0);
    assert.equal(st1.outbox.value.length, 2);
    assert.equal(saved.length, 2);
    st1.dispose();

    // Reconnect (simulated restart hydrating from persistence) drains in exact order with 0 duplicates.
    online = true;
    const tr2 = createMemoryTransport();
    const st2 = createState({
      storeId: 'default',
      instanceId: 'inst_wb_t4',
      principalHash: 'p4',
      transport: tr2,
      storage: makeStorage(),
      channelFactory: null,
      retryBaseMs: 10,
    });
    st2.registerActionExecutor(
      wb.ACTION_REPLY_SEND,
      wb.createReplySendExecutor({ commit, getLastSeq: () => st2.sync.peek().lastSeq }),
    );
    await st2.ready;
    st2.retryNow();
    st2.retryNow();
    const dl = Date.now() + 2_000;
    while (Date.now() < dl && (st2.outbox.value.length > 0 || saved.length > 0)) {
      await new Promise((r) => setTimeout(r, 15));
    }
    assert.deepEqual(committed, [
      { clientOpId: 'op-1', text: 'first offline', threadId: null },
      { clientOpId: 'op-2', text: 'second offline', threadId: 'msg-42' },
    ]);
    assert.equal(commitAttempts, 2);
    assert.equal(st2.outbox.value.length, 0);
    assert.equal(saved.length, 0);
    st2.dispose();
  });

  it('5. enforces plugin-owned default keymap (workbench + views Mod+1..9 + unbound slot 10; Linux/Win + macOS) and live [ui.shortcuts.plugins.*] + legacy override/unbind/reset', () => {
    const slotChords = ['Mod+1', 'Mod+2', 'Mod+3', 'Mod+4', 'Mod+5', 'Mod+6', 'Mod+7', 'Mod+8', 'Mod+9'];
    const slotChords10 = [...slotChords, ''];
    const emptySlots10 = slotChords10.map(() => '');
    const wbDefaults = ['Mod+Comma', 'Mod+Shift+f', 'Mod+Shift+p', 'Mod+p'];
    const allDefaults = [...slotChords, ...wbDefaults];
    const viewSlotWhen = "!focus.capture && !(focus.layer in ['modal', 'confirm'])";
    const bareGuard = '!focus.editable && !focus.capture && !overlay.open';
    const strictBareGuard = '!focus.editable && !focus.capture && !focus.activatable && !focus.composite && !overlay.open';
    const viewsDecls: import('../index.ts').WorkbenchPluginShortcutDecl[] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10].map((slot) => ({
      plugin: 'views',
      command: `views.switch_slot_${slot}`,
      chord: slot <= 9 ? `Mod+${slot}` : '',
      when: viewSlotWhen,
      args: { slot },
      title: `Switch to view ${slot}`,
      door: 'two-way',
      firstParty: true,
    }));
    const withViews = [...wb.DEFAULT_WORKBENCH_SHORTCUTS, ...viewsDecls];
    assert.equal(wb.DEFAULT_FOCUS_OMNI_INPUT_CHORD, 'Mod+p');
    assert.deepEqual(wb.DEFAULT_VIEW_SLOT_CHORDS, slotChords);
    assert.deepEqual([...wb.BUILTIN_DEFAULT_CHORDS].sort(), wbDefaults);

    // Manifest parse + offline snap:mvp_plugins cache round-trip preserves 1P & Ring 2 shortcuts and strips tainted/ring3b/cross-plugin entries.
    const parsedMf = wb.parseWorkbenchPluginManifest({
      enabled: [
        {
          name: 'views',
          ring: 'ring1a',
          trust: 'first-party',
          shortcuts: [
            ...viewsDecls.map(({ plugin: _p, firstParty: _f, ...rest }) => rest),
            { command: 'workbench.hijack', chord: 'Alt+h' },
          ],
        },
        {
          name: 'oop_keys',
          sha16: '0123456789abcdef',
          ring: 'ring2',
          trust: 'sandboxed',
          blocks: [{
            kind: 'oop_keys.panel',
            title: 'OOP Keys Panel',
            capabilities: { capabilities: ['ui.read'] },
            representations: [{ paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/index.js' }],
          }],
          shortcuts: [
            { command: 'oop_keys.ping', chord: 'alt+k', when: "pane.kind == 'oop_keys.panel'", title: 'Ping', door: 'read' },
            { command: 'views.hijack', chord: 'Alt+j', when: "pane.kind == 'oop_keys.panel'" },
          ],
        },
        {
          name: 'repo_bad',
          sha16: 'fedcba9876543210',
          ring: 'ring3b',
          trust: 'sandboxed',
          tainted: true,
          blocks: [{
            kind: 'repo_bad.note',
            title: 'Repo Note',
            capabilities: { capabilities: ['ui.read'] },
            representations: [{ paradigm: 'imp.doc@1', min_version: 1, max_version: 1, offline: 'snapshot', spec_ref: 'ui/note.json' }],
          }],
          shortcuts: [{ command: 'repo_bad.noop', chord: 'Alt+b' }],
        },
      ],
      disabled: [],
    });
    assert.ok(parsedMf);
    const cachedMf = wb.parseWorkbenchPluginManifest(wb.serializePluginManifestForCache(parsedMf));
    assert.ok(cachedMf);
    const collected = wb.collectPluginShortcuts(cachedMf.enabled, []);
    assert.equal(collected.filter((d) => d.plugin === 'workbench').length, 10);
    assert.equal(collected.filter((d) => d.plugin === 'views').length, 10);
    assert.deepEqual(
      collected.filter((d) => d.plugin === 'oop_keys').map((d) => [d.command, d.chord, d.firstParty]),
      [['oop_keys.ping', 'Alt+k', false]],
    );
    assert.equal(collected.some((d) => d.plugin === 'repo_bad' || d.command.includes('hijack')), false);
    assert.equal(wb.collectPluginShortcuts(cachedMf.enabled, ['views']).some((d) => d.plugin === 'views'), false);

    // mergeSettingsSchemaAndValues preserves warnings & inactiveShortcutOverrides for offline/split parity.
    const mergedSnap = settingsMod.mergeSettingsSchemaAndValues(
      { schemaHash: 'h1', sections: [] },
      {
        schemaHash: 'h1',
        file: { path: '/tmp/c.toml', exists: true, writable: true, baseHash: 'b1' },
        values: {},
        warnings: [{ code: 'W_USER_SHADOWED_DEFAULT', severity: 'warning', path: 'ui.shortcuts.plugins.views', message: 'shadowed' }],
        inactiveShortcutOverrides: [{ plugin: 'views', path: 'ui.shortcuts.plugins.views', reason: 'disabled', overrides: { 'views.switch_slot_1': 'Alt+1' } }],
      },
    );
    assert.equal(mergedSnap.warnings?.[0]?.code, 'W_USER_SHADOWED_DEFAULT');
    assert.deepEqual(mergedSnap.inactiveShortcutOverrides?.[0]?.overrides, { 'views.switch_slot_1': 'Alt+1' });

    for (const platform of ['other', 'mac'] as const) {
      const ac = new AbortController();
      const fired: string[] = [];
      let bindAc = new AbortController();
      const engine = createKeyEngine({
        signal: ac.signal,
        target: null,
        preset: 'minimal',
        platform,
        onDispatch: ({ command }) => {
          fired.push(command);
        },
      });
      const applyOverrides = (
        ov?: import('../index.ts').ShortcutOverrides,
        decls: readonly import('../index.ts').WorkbenchPluginShortcutDecl[] = withViews,
        disabled?: readonly string[],
      ): import('../index.ts').ResolvedWorkbenchKeymap => {
        bindAc.abort();
        bindAc = new AbortController();
        const resolved = wb.resolveWorkbenchKeymap(ov, platform, decls, disabled);
        engine.setPreset(resolved.preset);
        engine.setSingleKeyPrefixesEnabled(resolved.needsSingleKeyPrefix);
        assert.deepEqual(engine.register(resolved.registrations, { signal: bindAc.signal }), []);
        return resolved;
      };

      // Without `views` declarations (omitted or disabled), Workbench binds strictly its 3 own chords and unloads Mod+1..9.
      const wbOnlyKm = applyOverrides({ bindings: {} }, wb.DEFAULT_WORKBENCH_SHORTCUTS);
      assert.deepEqual(wbOnlyKm.builtinChords, wbDefaults);
      assert.deepEqual(wbOnlyKm.viewSlotChords, emptySlots10);
      assert.deepEqual(engine.chordsFor('layout.switch_view'), []);
      assert.deepEqual(engine.chordsFor('views.switch_slot_1'), []);

      const baseKm = applyOverrides({ bindings: {} });
      assert.equal(baseKm.preset, 'minimal');
      assert.equal(baseKm.focusOmniInputChord, 'Mod+p');
      assert.deepEqual(baseKm.viewSlotChords, slotChords10);
      assert.deepEqual(baseKm.builtinChords, allDefaults);
      assert.deepEqual(baseKm.userChords, []);
      assert.equal(baseKm.needsSingleKeyPrefix, false);
      for (const reg of baseKm.registrations) {
        if (reg.command !== null) {
          assert.match(reg.command, /^[a-z][a-z0-9_-]*(\.[a-z][a-z0-9_-]*)+$/, `invalid dispatcher command id ${reg.command}`);
        }
      }

      assert.deepEqual(engine.chordsFor('workbench.feedback.open'), ['Mod+Shift+f']);
      assert.deepEqual(engine.chordsFor('workbench.omnibox.focus'), ['Mod+Shift+p']);
      assert.deepEqual(engine.chordsFor('workbench.omnibox.input'), ['Mod+p']);
      assert.deepEqual(engine.chordsFor('omnibox.focus'), []);
      assert.deepEqual(engine.chordsFor('layout.switch_view'), []);
      for (let slot = 1; slot <= 9; slot++) {
        assert.deepEqual(engine.chordsFor(`views.switch_slot_${slot}`), [`Mod+${slot}`]);
      }
      assert.deepEqual(engine.chordsFor('views.switch_slot_10'), []);
      assert.deepEqual(engine.chordsFor('workbench.view.settings'), ['Mod+Comma']);
      assert.deepEqual(engine.chordsFor('workbench.shortcuts.help'), []);
      assert.equal(baseKm.openSettingsChord, 'Mod+Comma');

      const mkKey = (
        key: string,
        mods: { ctrl?: boolean; meta?: boolean; shift?: boolean; alt?: boolean; composing?: boolean; keyCode?: number } = {},
      ): KeyboardEvent =>
        ({
          key,
          code: '',
          keyCode: mods.keyCode ?? 0,
          ctrlKey: Boolean(mods.ctrl),
          metaKey: Boolean(mods.meta),
          shiftKey: Boolean(mods.shift),
          altKey: Boolean(mods.alt),
          repeat: false,
          isComposing: Boolean(mods.composing),
          defaultPrevented: false,
          target: null,
          preventDefault() {
            Object.defineProperty(this, 'defaultPrevented', { value: true, configurable: true });
          },
          stopPropagation() {},
        }) as unknown as KeyboardEvent;
      const mod = platform === 'mac' ? { meta: true } : { ctrl: true };
      const wrongMod = platform === 'mac' ? { ctrl: true } : { meta: true };
      const shiftedDigits = '!@#$%^&*(';

      // Every unmapped chord (plus sacred Mod+0, extra modifiers, wrong-platform Ctrl/Meta, and IME) MUST fire 0 commands.
      for (const ev of [
        mkKey(',', wrongMod),
        mkKey(',', { ...mod, alt: true }),
        mkKey(',', { ...mod, composing: true }),
        mkKey(',', { ...mod, keyCode: 229 }),
        mkKey('k', mod),
        mkKey('[', mod),
        mkKey(']', mod),
        mkKey('0', mod),
        mkKey('A', { ...mod, shift: true }),
        mkKey('R', { ...mod, shift: true }),
        mkKey('p', wrongMod),
        mkKey('p', { ...mod, alt: true }),
        mkKey('p', { ...mod, composing: true }),
        ...[1, 2, 3, 4, 5, 6, 7, 8, 9].flatMap((slot) => [
          mkKey(String(slot), wrongMod),
          mkKey(String(slot), { ...mod, shift: true }),
          mkKey(shiftedDigits[slot - 1]!, { ...mod, shift: true }),
          mkKey(String(slot), { ...mod, alt: true }),
          mkKey(String(slot), { ctrl: true, meta: true }),
          mkKey(String(slot), { ...mod, composing: true }),
          mkKey(String(slot), { ...mod, keyCode: 229 }),
        ]),
        mkKey('?', { shift: true }),
        mkKey('/'),
        mkKey('g'),
        mkKey('c'),
        mkKey(' '),
      ]) {
        engine.handleKeyDown(ev);
        assert.equal(ev.defaultPrevented, false, `unmapped chord ${ev.key} prevented default on ${platform}`);
      }
      assert.deepEqual(fired, [], `unmapped chords fired on ${platform}: ${fired.join(',')}`);

      // All built-in chords fire cleanly (incl. CapsLock P without Shift for Mod+p, Mod+, for Settings, and Mod+1..9 in editable/popover context).
      const modPEv = mkKey('p', mod);
      const modPCapsEv = mkKey('P', mod);
      const modCommaEv = mkKey(',', mod);
      engine.handleKeyDown(modPEv);
      engine.handleKeyDown(modPCapsEv);
      engine.handleKeyDown(mkKey(platform === 'mac' ? 'p' : 'P', { ...mod, shift: true }));
      engine.handleKeyDown(mkKey(platform === 'mac' ? 'f' : 'F', { ...mod, shift: true }));
      engine.handleKeyDown(modCommaEv);
      assert.equal(modPEv.defaultPrevented, true, `Mod+p must preventDefault on ${platform}`);
      assert.equal(modPCapsEv.defaultPrevented, true, `CapsLock Mod+P must preventDefault on ${platform}`);
      assert.equal(modCommaEv.defaultPrevented, true, `Mod+, must preventDefault on ${platform}`);
      assert.deepEqual(fired, ['workbench.omnibox.input', 'workbench.omnibox.input', 'workbench.omnibox.focus', 'workbench.feedback.open', 'workbench.view.settings']);
      fired.length = 0;

      engine.setContext('focus.editable', true);
      engine.setContext('focus.layer', 'popover');
      assert.equal(engine.handleKeyDown(mkKey(',', mod)), true, `Mod+, must fire in editable/popover on ${platform}`);
      assert.deepEqual(fired, ['workbench.view.settings']);
      fired.length = 0;
      for (let slot = 1; slot <= 9; slot++) {
        const ev = mkKey(String(slot), mod);
        assert.equal(engine.handleKeyDown(ev), true, `Mod+${slot} must fire on ${platform}`);
        assert.equal(ev.defaultPrevented, true, `Mod+${slot} must preventDefault on ${platform}`);
      }
      assert.deepEqual(fired, [1, 2, 3, 4, 5, 6, 7, 8, 9].map((s) => `views.switch_slot_${s}`));
      fired.length = 0;

      // Modal/confirm focus layers and focus.capture (shortcut-capture inputs) block Mod+1..9 and Mod+, without preventDefault.
      for (const layer of ['modal', 'confirm'] as const) {
        engine.setContext('focus.layer', layer);
        for (const k of ['2', ','] as const) {
          const ev = mkKey(k, mod);
          assert.equal(engine.handleKeyDown(ev), false, `Mod+${k} must be blocked in ${layer} on ${platform}`);
          assert.equal(ev.defaultPrevented, false);
        }
      }
      engine.setContext('focus.layer', undefined);
      engine.setContext('focus.capture', true);
      for (const k of ['2', ','] as const) {
        const capEv = mkKey(k, mod);
        assert.equal(engine.handleKeyDown(capEv), false, `Mod+${k} must be blocked in focus.capture on ${platform}`);
        assert.equal(capEv.defaultPrevented, false);
      }
      engine.setContext('focus.capture', undefined);
      engine.setContext('focus.editable', undefined);
      assert.deepEqual(fired, []);

      // Live `[ui.shortcuts].bindings` user override activates `Alt+,` + multi-stroke `g c` and unbinds `Mod+Shift+f` via `""`,
      // while existing user-scoped `toggle_omni = "Mod+Shift+p"` / `toggle_feedback = "Mod+Shift+f"` keeps `Mod+p` active.
      const snap = makeSnapshot([
        {
          id: 'ui.shortcuts',
          title: 'Keyboard Shortcuts',
          description: '',
          category: 'appearance',
          order: 20,
          fields: [
            makeField({
              path: 'ui.shortcuts.preset',
              key: 'preset',
              effectiveValue: 'minimal',
            }),
            makeField({
              path: 'ui.shortcuts.toggle_omni',
              key: 'toggle_omni',
              source: 'user',
              modified: true,
              userValue: 'Mod+Shift+p',
              effectiveValue: 'Mod+Shift+p',
            }),
            makeField({
              path: 'ui.shortcuts.toggle_feedback',
              key: 'toggle_feedback',
              source: 'user',
              modified: true,
              userValue: 'Mod+Shift+f',
              effectiveValue: 'Mod+Shift+f',
            }),
            makeField({
              path: 'ui.shortcuts.bindings',
              key: 'bindings',
              control: 'record_map',
              source: 'user',
              modified: true,
              userValue: {
                'workbench.view.settings': 'Alt+,',
                'workbench.view.chat': 'g c',
                'workbench.feedback.open': '',
              },
              effectiveValue: {
                'workbench.view.settings': 'Alt+,',
                'workbench.view.chat': 'g c',
                'workbench.feedback.open': '',
              },
            }),
          ],
        },
      ]);
      const ov = settingsMod.extractShortcutOverrides(snap);
      assert.equal(ov.preset, 'minimal');
      assert.equal(ov.bindings['workbench.view.settings'], 'Alt+,');
      assert.equal(ov.bindings['workbench.view.chat'], 'g c');
      assert.equal(ov.bindings['workbench.feedback.open'], '');
      const userKm = applyOverrides(ov);
      // Unbinding `Mod+Shift+f` & rebinding `workbench.view.settings` leaves `Mod+1..9`, `Mod+Shift+p`, and `Mod+p` in `builtinChords`.
      assert.deepEqual(userKm.builtinChords, [...slotChords, 'Mod+Shift+p', 'Mod+p']);
      assert.deepEqual(userKm.userChords, ['Alt+Comma', 'g c']);
      assert.equal(userKm.needsSingleKeyPrefix, true);

      // Legacy `[ui.shortcuts] open_settings = ""` disables the default `Mod+Comma` chord cleanly.
      const legacyUnbindSnap = makeSnapshot([
        {
          id: 'ui.shortcuts',
          title: 'Keyboard Shortcuts',
          description: '',
          category: 'appearance',
          order: 20,
          fields: [
            makeField({
              path: 'ui.shortcuts.open_settings',
              key: 'open_settings',
              source: 'user',
              modified: true,
              userValue: '',
              effectiveValue: '',
            }),
          ],
        },
      ]);
      const legacyUnbindOv = settingsMod.extractShortcutOverrides(legacyUnbindSnap);
      assert.equal(legacyUnbindOv.openSettings, '');
      const legacyUnbindKm = wb.resolveWorkbenchKeymap(legacyUnbindOv, platform, withViews);
      assert.equal(legacyUnbindKm.openSettingsChord, '');
      assert.equal(legacyUnbindKm.builtinChords.includes('Mod+Comma'), false);

      // Rebinding `workbench.omnibox.focus` or `omnibox.focus` to a non-modifier chord enables single-key guard on `user` layer.
      const reboundOmni = wb.resolveWorkbenchKeymap({ bindings: { 'workbench.omnibox.focus': '/' } }, platform, withViews);
      assert.deepEqual(reboundOmni.builtinChords, [...slotChords, 'Mod+Comma', 'Mod+Shift+f', 'Mod+p']);
      assert.deepEqual(reboundOmni.userChords, ['Slash']);
      assert.equal(reboundOmni.needsSingleKeyPrefix, true);
      const slashReg = reboundOmni.registrations.find((r) => r.chord === 'Slash');
      assert.equal(slashReg?.when, bareGuard);
      const reboundInput = wb.resolveWorkbenchKeymap({ bindings: { 'omnibox.focus': 'i' } }, platform, withViews);
      assert.equal(reboundInput.focusOmniInputChord, 'i');
      assert.deepEqual(reboundInput.builtinChords, [...slotChords, 'Mod+Comma', 'Mod+Shift+f', 'Mod+Shift+p']);
      assert.deepEqual(reboundInput.userChords, ['i']);
      assert.equal(reboundInput.needsSingleKeyPrefix, true);
      assert.equal(reboundInput.registrations.find((r) => r.chord === 'i')?.when, bareGuard);
      assert.equal(wb.resolveWorkbenchKeymap({ preset: 'standard', bindings: {} }).preset, 'standard');
      assert.equal(wb.resolveWorkbenchKeymap({ preset: 'vim', bindings: {} }).needsSingleKeyPrefix, true);

      engine.handleKeyDown(mkKey(',', { alt: true }));
      engine.handleKeyDown(mkKey(',', mod));
      engine.handleKeyDown(mkKey('F', { ...mod, shift: true }));
      engine.handleKeyDown(mkKey('g'));
      engine.handleKeyDown(mkKey('c'));
      engine.handleKeyDown(mkKey('p', mod));
      assert.deepEqual(fired, ['workbench.view.settings', 'workbench.view.chat', 'workbench.omnibox.input']);

      // Unbinding `omnibox.focus` via `""` leaves `Mod+p` unhandled (restoring native browser Print).
      fired.length = 0;
      const unboundInputKm = applyOverrides({ bindings: { 'omnibox.focus': '' } });
      assert.equal(unboundInputKm.focusOmniInputChord, '');
      assert.deepEqual(unboundInputKm.builtinChords, [...slotChords, 'Mod+Comma', 'Mod+Shift+f', 'Mod+Shift+p']);
      assert.deepEqual(engine.chordsFor('workbench.omnibox.input'), []);
      assert.deepEqual(engine.chordsFor('omnibox.focus'), []);
      const printEv = mkKey('p', mod);
      assert.equal(engine.handleKeyDown(printEv), false);
      assert.equal(printEv.defaultPrevented, false);
      assert.deepEqual(fired, []);

      // Swapping `omnibox.focus` and `workbench.omnibox.focus` succeeds with 0 conflicts.
      const swappedKm = applyOverrides({
        bindings: { 'omnibox.focus': 'Mod+Shift+p', 'workbench.omnibox.focus': 'Mod+p' },
      });
      assert.deepEqual(swappedKm.builtinChords, [...slotChords, 'Mod+Comma', 'Mod+Shift+f']);
      assert.deepEqual(swappedKm.userChords, ['Mod+Shift+p', 'Mod+p']);
      assert.deepEqual(engine.chordsFor('workbench.omnibox.input'), ['Mod+Shift+p']);
      assert.deepEqual(engine.chordsFor('workbench.omnibox.focus'), ['Mod+p']);
      engine.handleKeyDown(mkKey('p', mod));
      engine.handleKeyDown(mkKey(platform === 'mac' ? 'p' : 'P', { ...mod, shift: true }));
      assert.deepEqual(fired, ['workbench.omnibox.focus', 'workbench.omnibox.input']);

      // Custom command overriding Mod+1 (incl. platform-expanded alias & multi-stroke prefix), individual unbind & rebind.
      fired.length = 0;
      const nativeAlias = platform === 'mac' ? 'Meta+4' : 'Ctrl+4';
      const slotOvKm = applyOverrides({
        bindings: {
          'workbench.view.settings': 'Mod+1',
          'layout.switch_view_2': 'Alt+2',
          'layout.switch_view_3': '',
          'workbench.nav.back': nativeAlias,
          'workbench.nav.customize': 'Mod+5 c',
          'layout.switch_view_6': 'g 6',
        },
      });
      assert.deepEqual(slotOvKm.viewSlotChords, ['', 'Alt+2', '', '', '', 'g 6', 'Mod+7', 'Mod+8', 'Mod+9', '']);
      assert.deepEqual(slotOvKm.builtinChords, ['Mod+7', 'Mod+8', 'Mod+9', 'Mod+Shift+f', 'Mod+Shift+p', 'Mod+p']);
      assert.equal(slotOvKm.needsSingleKeyPrefix, true);
      assert.equal(slotOvKm.registrations.find((r) => r.chord === 'Alt+2')?.when, viewSlotWhen);
      assert.equal(
        slotOvKm.registrations.find((r) => r.chord === 'g 6')?.when,
        `${viewSlotWhen} && !focus.editable && !focus.activatable && !focus.composite && !overlay.open`,
      );
      assert.deepEqual(engine.chordsFor('views.switch_slot_1'), []);
      assert.deepEqual(engine.chordsFor('views.switch_slot_2'), ['Alt+2']);
      assert.deepEqual(engine.chordsFor('views.switch_slot_3'), []);
      assert.deepEqual(engine.chordsFor('views.switch_slot_4'), []);
      assert.deepEqual(engine.chordsFor('views.switch_slot_5'), []);
      assert.deepEqual(engine.chordsFor('views.switch_slot_6'), ['g 6']);
      assert.deepEqual(engine.chordsFor('workbench.view.settings'), ['Mod+1']);
      for (const k of ['2', '3', '6']) {
        const ev = mkKey(k, mod);
        assert.equal(engine.handleKeyDown(ev), false, `unbound Mod+${k} must pass through on ${platform}`);
        assert.equal(ev.defaultPrevented, false);
      }
      engine.handleKeyDown(mkKey('1', mod));
      engine.handleKeyDown(mkKey('2', { alt: true }));
      engine.handleKeyDown(mkKey('4', mod));
      engine.handleKeyDown(mkKey('5', mod));
      engine.handleKeyDown(mkKey('c'));
      engine.handleKeyDown(mkKey('g'));
      engine.handleKeyDown(mkKey('6'));
      engine.handleKeyDown(mkKey('7', mod));
      assert.deepEqual(fired, [
        'workbench.view.settings',
        'views.switch_slot_2',
        'workbench.nav.back',
        'workbench.nav.customize',
        'views.switch_slot_6',
        'views.switch_slot_7',
      ]);

      // Swapping slots 1 and 2, and displacing slot 2 by rebinding slot 1 onto Mod+2, both yield 0 conflicts.
      const swapSlotsKm = applyOverrides({
        bindings: { 'layout.switch_view_1': 'Mod+2', 'layout.switch_view_2': 'Mod+1' },
      });
      assert.deepEqual(swapSlotsKm.viewSlotChords.slice(0, 3), ['Mod+2', 'Mod+1', 'Mod+3']);
      const displaceSlotKm = applyOverrides({ bindings: { 'layout.switch_view_1': 'Mod+2' } });
      assert.deepEqual(displaceSlotKm.viewSlotChords.slice(0, 3), ['Mod+2', '', 'Mod+3']);
      assert.deepEqual(engine.chordsFor('views.switch_slot_2'), []);

      // Wholesale unbind via `layout.switch_view = ""` clears all Mod+1..9 (and standard g 1..9);
      // explicit per-slot rebind wins regardless of key order.
      fired.length = 0;
      const allOffKm = applyOverrides({ preset: 'standard', bindings: { 'layout.switch_view': '' } });
      assert.deepEqual(allOffKm.builtinChords, ['Mod+Comma', 'Mod+Shift+f', 'Mod+Shift+p', 'Mod+Shift+s', 'Mod+p']);
      assert.deepEqual(allOffKm.viewSlotChords, emptySlots10);
      assert.deepEqual(engine.chordsFor('layout.switch_view'), []);
      for (let slot = 1; slot <= 9; slot++) {
        const ev = mkKey(String(slot), mod);
        assert.equal(engine.handleKeyDown(ev), false);
        assert.equal(ev.defaultPrevented, false);
        assert.deepEqual(engine.chordsFor(`views.switch_slot_${slot}`), []);
      }
      engine.handleKeyDown(mkKey('g'));
      engine.handleKeyDown(mkKey('1'));
      assert.deepEqual(fired, []);
      const partialOffKm = applyOverrides({
        bindings: { 'layout.switch_view_1': 'Alt+1', 'layout.switch_view': '' },
      });
      assert.deepEqual(partialOffKm.viewSlotChords, ['Alt+1', '', '', '', '', '', '', '', '', '']);
      assert.deepEqual(partialOffKm.userChords, ['Alt+1']);

      // Canonical `[ui.shortcuts.plugins.<p>]` overrides beat legacy bindings, support slot 10 + wholesale `views.switch_slot = ""`
      // + `chord_timeout_ms`, ignore cross-plugin/inactive overrides, and unload cleanly when `views` is disabled.
      const plugSnap: import('../index.ts').SettingsSnapshot = {
        ...makeSnapshot([
          {
            id: 'ui.shortcuts',
            title: 'Keyboard Shortcuts',
            description: '',
            category: 'appearance',
            order: 20,
            fields: [
              makeField({ path: 'ui.shortcuts.chord_timeout_ms', key: 'chord_timeout_ms', effectiveValue: 1800 }),
              makeField({ path: 'ui.shortcuts.bindings', key: 'bindings', control: 'record_map', effectiveValue: { 'layout.switch_view_1': 'Alt+9', 'key.show_help': 'Alt+h' } }),
            ],
          },
          {
            id: 'ui.shortcuts.plugins',
            title: 'Plugin Shortcuts',
            description: '',
            category: 'appearance',
            order: 21,
            fields: [
              makeField({
                path: 'ui.shortcuts.plugins.views',
                key: 'views',
                control: 'record_map',
                source: 'user',
                modified: true,
                userValue: { 'views.switch_slot': '', 'views.switch_slot_1': 'Alt+1', 'views.switch_slot_10': 'Alt+0' },
                effectiveValue: { 'views.switch_slot': '', 'views.switch_slot_1': 'Alt+1', 'views.switch_slot_10': 'Alt+0', 'workbench.feedback.open': 'Alt+x' },
              }),
              makeField({
                path: 'ui.shortcuts.plugins.workbench',
                key: 'workbench',
                control: 'record_map',
                source: 'user',
                modified: true,
                userValue: { 'workbench.shortcuts.help': 'Alt+h' },
                effectiveValue: { 'workbench.shortcuts.help': 'Alt+h' },
              }),
              makeField({
                path: 'ui.shortcuts.plugins.ghost',
                key: 'ghost',
                control: 'record_map',
                effectiveValue: { 'ghost.run': 'Alt+g' },
              }),
            ],
          },
        ]),
        inactiveShortcutOverrides: [{ plugin: 'ghost', path: 'ui.shortcuts.plugins.ghost', reason: 'disabled', overrides: { 'ghost.run': 'Alt+g' } }],
      };
      const plugOv = settingsMod.extractShortcutOverrides(plugSnap);
      assert.equal(plugOv.chordTimeoutMs, 1800);
      assert.equal(plugOv.plugins?.['ghost'], undefined);
      const plugKm = applyOverrides(plugOv);
      assert.deepEqual(plugKm.viewSlotChords, ['Alt+1', '', '', '', '', '', '', '', '', 'Alt+0']);
      assert.equal(plugKm.openFeedbackChord, 'Mod+Shift+f', 'cross-plugin override rejected');
      assert.deepEqual(engine.chordsFor('workbench.shortcuts.help'), ['Alt+h']);
      assert.deepEqual(engine.chordsFor('key.show_help'), []);
      fired.length = 0;
      engine.handleKeyDown(mkKey('1', { alt: true }));
      engine.handleKeyDown(mkKey('0', { alt: true }));
      engine.handleKeyDown(mkKey('h', { alt: true }));
      assert.deepEqual(fired, ['views.switch_slot_1', 'views.switch_slot_10', 'workbench.shortcuts.help']);

      // Settings page-search indexes declared shortcuts and strips raw `ui.shortcuts.bindings` / `ui.shortcuts.plugins`.
      const searchItems = settingsMod.buildSettingsSearchItems(plugSnap, { pluginShortcuts: withViews, platform });
      assert.equal(searchItems.some((it) => it.id === 'setting:ui.shortcuts.bindings'), false);
      assert.equal(searchItems.some((it) => it.id === 'setting:ui.shortcuts.plugins.views'), false);
      assert.equal(searchItems.some((it) => it.label === 'Switch to view 10' && it.badge === keyMod.formatChord('Alt+0', platform)), true);

      // Disabling `views` unloads all `views` defaults & overrides inertly; re-enabling restores them.
      const disKm = applyOverrides(plugOv, withViews, ['views']);
      assert.deepEqual(disKm.builtinChords, wbDefaults);
      assert.deepEqual(disKm.viewSlotChords, emptySlots10);
      assert.deepEqual(disKm.userChords, ['Alt+h']);
      assert.equal(engine.handleKeyDown(mkKey('1', mod)), false);
      assert.equal(engine.handleKeyDown(mkKey('1', { alt: true })), false);
      assert.equal(engine.handleKeyDown(mkKey('0', { alt: true })), false);
      const reKm = applyOverrides(plugOv, withViews, []);
      assert.deepEqual(reKm.viewSlotChords, ['Alt+1', '', '', '', '', '', '', '', '', 'Alt+0']);

      // OD-5(A) auto-safety parity with K1: strict guard for bare Space/Enter & multi-stroke bare leaders,
      // bare guard for single-stroke bare/Shift+<char>, and no guard for modified or non-character keys (F2/F6).
      fired.length = 0;
      const safetyKm = applyOverrides({
        bindings: {},
        plugins: {
          workbench: {
            'workbench.view.settings': 'Space',
            'workbench.shortcuts.help': 'Enter',
            'workbench.nav.back': 'F2',
            'workbench.nav.customize': { chord: 'F6', when: "view.id == 'tasks'" },
            'workbench.view.chat': 'Shift+g',
            'workbench.view.tasks': { chord: 'j', when: "view.id == 'a' || view.id == 'b'" },
            'workbench.view.diff': { chord: 'k', when: `view.id == 'a' && ${bareGuard}` },
            'workbench.view.docs': 'Shift+Enter',
          },
          views: { 'views.switch_slot_6': 'g 6' },
        },
      });
      const regWhen = (chord: string): string | undefined =>
        safetyKm.registrations.find((r) => r.chord === chord && r.command !== null)?.when;
      assert.equal(regWhen('Space'), `${viewSlotWhen} && !focus.editable && !focus.activatable && !focus.composite && !overlay.open`);
      assert.equal(regWhen('Enter'), strictBareGuard);
      assert.equal(regWhen('F2'), undefined);
      assert.equal(regWhen('F6'), "view.id == 'tasks'");
      assert.equal(regWhen('Shift+g'), bareGuard);
      assert.equal(regWhen('j'), `(view.id == 'a' || view.id == 'b') && ${bareGuard}`);
      assert.equal(regWhen('k'), `view.id == 'a' && ${bareGuard}`);
      assert.equal(regWhen('Shift+Enter'), undefined);
      for (const ctxKey of ['focus.activatable', 'focus.composite'] as const) {
        engine.setContext(ctxKey, true);
        for (const k of [' ', 'Enter', 'g']) {
          const ev = mkKey(k);
          assert.equal(engine.handleKeyDown(ev), false, `${JSON.stringify(k)} must not fire with ${ctxKey}=true`);
          assert.equal(ev.defaultPrevented, false, `${JSON.stringify(k)} must not preventDefault with ${ctxKey}=true`);
        }
        engine.setContext(ctxKey, undefined);
      }
      assert.deepEqual(fired, []);
      assert.equal(engine.handleKeyDown(mkKey(' ')), true);
      engine.setContext('focus.editable', true);
      engine.setContext('overlay.open', true);
      assert.equal(engine.handleKeyDown(mkKey('F2')), true, 'F2 must stay unguarded inside inputs/overlays');
      engine.setContext('focus.editable', undefined);
      engine.setContext('overlay.open', undefined);
      assert.deepEqual(fired, ['workbench.view.settings', 'workbench.nav.back']);

      // Scoped structured overrides (platform, when, args) match K1 `is_default_muted` without muting
      // defaults on the other platform or globally, including in Settings `buildShortcutGroups`.
      const otherPlat = platform === 'mac' ? 'other' : 'mac';
      const scopedViews: Record<string, import('../index.ts').ShortcutOverrideValue> = {
        'views.switch_slot_1': { chord: 'Alt+1', platform: otherPlat },
        'views.switch_slot_2': { chord: '', platform: otherPlat },
        'views.switch_slot_3': { chord: '', platform },
        'views.switch_slot_4': { chord: '', when: "view.id == 'diff'" },
        'views.switch_slot_5': { chord: '', when: '!focus.capture' },
        'views.switch_slot_6': { chord: '', args: { slot: 99 } },
        'views.switch_slot_7': { chord: '', args: { slot: 7 } },
        'views.switch_slot_8': [{ chord: '' }, { chord: 'Alt+8', platform: otherPlat }],
        'views.switch_slot_9': { chord: 'Alt+9', platform },
      };
      const scopedKm = applyOverrides({ bindings: {}, plugins: { views: scopedViews } });
      assert.deepEqual(scopedKm.viewSlotChords, ['Mod+1', 'Mod+2', '', 'Mod+4', '', 'Mod+6', '', '', 'Alt+9', '']);
      assert.deepEqual(
        scopedKm.registrations.find((r) => r.chord === 'Mod+4' && r.command === null && r.layer === 'user'),
        { chord: 'Mod+4', command: null, layer: 'user', when: `(${viewSlotWhen}) && (view.id == 'diff')` },
      );
      fired.length = 0;
      engine.setContext('view.id', 'chat');
      assert.deepEqual(engine.chordsFor('views.switch_slot_4'), ['Mod+4']);
      assert.equal(engine.handleKeyDown(mkKey('1', mod)), true);
      assert.equal(engine.handleKeyDown(mkKey('1', { alt: true })), false);
      assert.equal(engine.handleKeyDown(mkKey('2', mod)), true);
      assert.equal(engine.handleKeyDown(mkKey('3', mod)), false);
      assert.equal(engine.handleKeyDown(mkKey('4', mod)), true);
      assert.equal(engine.handleKeyDown(mkKey('5', mod)), false);
      assert.equal(engine.handleKeyDown(mkKey('6', mod)), true);
      assert.equal(engine.handleKeyDown(mkKey('7', mod)), false);
      assert.equal(engine.handleKeyDown(mkKey('8', mod)), false);
      assert.equal(engine.handleKeyDown(mkKey('9', { alt: true })), true);
      engine.setContext('view.id', 'diff');
      assert.deepEqual(engine.chordsFor('views.switch_slot_4'), []);
      const diffMod4 = mkKey('4', mod);
      assert.equal(engine.handleKeyDown(diffMod4), false);
      assert.equal(diffMod4.defaultPrevented, false);
      engine.setContext('view.id', undefined);
      assert.deepEqual(fired, ['views.switch_slot_1', 'views.switch_slot_2', 'views.switch_slot_4', 'views.switch_slot_6', 'views.switch_slot_9']);

      // Platform-scoped wholesale `views.switch_slot` unbind only affects its target platform;
      // `[]` wholesale unbind keeps explicit `Mod+5` and unbinds slots whose override targets `otherPlat`.
      assert.deepEqual(
        applyOverrides({ bindings: {}, plugins: { views: { 'views.switch_slot': { chord: '', platform: otherPlat } } } }).viewSlotChords,
        slotChords10,
      );
      assert.deepEqual(
        applyOverrides({ bindings: {}, plugins: { views: { 'views.switch_slot': { chord: '', platform } } } }).viewSlotChords,
        emptySlots10,
      );
      const arrOffViews: Record<string, import('../index.ts').ShortcutOverrideValue> = {
        'views.switch_slot': [],
        'views.switch_slot_1': { chord: 'Alt+1', platform: otherPlat },
        'views.switch_slot_5': 'Mod+5',
      };
      assert.deepEqual(
        applyOverrides({ bindings: {}, plugins: { views: arrOffViews } }).viewSlotChords,
        ['', '', '', '', 'Mod+5', '', '', '', '', ''],
      );

      // Nested prototype keys inside structured `args` are rejected cleanly.
      const protoArgs = JSON.parse('{"nested":{"__proto__":{"polluted":1}}}') as Record<string, unknown>;
      assert.equal(
        applyOverrides({ bindings: {}, plugins: { views: { 'views.switch_slot_1': { chord: 'Alt+1', args: protoArgs } } } }).viewSlotChords[0],
        'Mod+1',
      );

      const mkViewsSearch = (val: Record<string, unknown>) => {
        const s = makeSnapshot([
          { id: 'ui.shortcuts', title: 'Keyboard Shortcuts', description: '', category: 'appearance', order: 20, fields: [] },
          {
            id: 'ui.shortcuts.plugins', title: 'Plugin Shortcuts', description: '', category: 'appearance', order: 21,
            fields: [makeField({ path: 'ui.shortcuts.plugins.views', key: 'views', control: 'record_map', source: 'user', modified: true, userValue: val, effectiveValue: val })],
          },
        ]);
        return settingsMod.buildSettingsSearchItems(s, { pluginShortcuts: withViews, platform });
      };
      const scopedSearch = mkViewsSearch(scopedViews);
      const badgeOf = (items: typeof scopedSearch, label: string): string | undefined =>
        items.find((it) => it.label === label)?.badge;
      assert.equal(badgeOf(scopedSearch, 'Switch to view 1'), keyMod.formatChord('Mod+1', platform));
      assert.equal(badgeOf(scopedSearch, 'Switch to view 2'), keyMod.formatChord('Mod+2', platform));
      assert.equal(badgeOf(scopedSearch, 'Switch to view 3'), 'Unbound');
      assert.equal(badgeOf(scopedSearch, 'Switch to view 4'), keyMod.formatChord('Mod+4', platform));
      assert.equal(badgeOf(scopedSearch, 'Switch to view 5'), 'Unbound');
      assert.equal(badgeOf(scopedSearch, 'Switch to view 6'), keyMod.formatChord('Mod+6', platform));
      assert.equal(badgeOf(scopedSearch, 'Switch to view 7'), 'Unbound');
      assert.equal(badgeOf(scopedSearch, 'Switch to view 8'), 'Unbound');
      assert.equal(badgeOf(scopedSearch, 'Switch to view 9'), keyMod.formatChord('Alt+9', platform));
      const arrOffSearch = mkViewsSearch(arrOffViews);
      assert.equal(badgeOf(arrOffSearch, 'Switch to view 1'), 'Unbound');
      assert.equal(badgeOf(arrOffSearch, 'Switch to view 2'), 'Unbound');
      assert.equal(badgeOf(arrOffSearch, 'Switch to view 5'), keyMod.formatChord('Mod+5', platform));
      assert.equal(arrOffSearch.some((it) => it.label === 'views.switch_slot'), false);

      // Reset removes user chords and restores all built-ins.
      fired.length = 0;
      const resetKm = applyOverrides({ bindings: {} });
      assert.deepEqual(resetKm.builtinChords, allDefaults);
      assert.deepEqual(resetKm.viewSlotChords, slotChords10);
      engine.handleKeyDown(mkKey(',', mod));
      engine.handleKeyDown(mkKey('g'));
      engine.handleKeyDown(mkKey('c'));
      engine.handleKeyDown(mkKey('f', { ...mod, shift: true }));
      engine.handleKeyDown(mkKey('p', mod));
      engine.handleKeyDown(mkKey('1', mod));
      assert.deepEqual(fired, ['workbench.view.settings', 'workbench.feedback.open', 'workbench.omnibox.input', 'views.switch_slot_1']);
      bindAc.abort();
      ac.abort();
    }
  });

  it('6. filters settings sections, formats 6-layer provenance, caps topbar to <=2 slots & scrubs secrets (§6.2 #1, #4)', () => {
    // Topbar strictly caps status slots at 2 in priority order.
    const slots = wb.selectTopStatusSlots([
      { id: 'extra', region: 'top-status', order: 30, label: 'Extra', render: () => ({} as HTMLElement) },
      { id: 'quota', region: 'top-status', order: 10, label: 'Quota', render: () => ({} as HTMLElement) },
      { id: 'agents', region: 'top-status', order: 20, label: 'Agents', render: () => ({} as HTMLElement) },
      { id: 'bottom', region: 'bottom-end', order: 1, label: 'Settings', render: () => ({} as HTMLElement) },
    ]);
    assert.deepEqual(
      slots.map((s) => s.id),
      ['quota', 'agents'],
    );
    assert.equal(wb.MAX_TOP_STATUS_SLOTS, 2);

    // Settings search + modifiedOnly + 6-layer provenance badges.
    const sections: import('../index.ts').SettingsSectionView[] = [
      {
        id: 'ui',
        title: 'Appearance & UI Server',
        description: 'Theme and loopback UI.',
        category: 'appearance',
        order: 10,
        fields: [
          makeField({
            path: 'ui.theme',
            key: 'theme',
            title: 'Theme',
            control: 'enum',
            schema: { type: 'string', enum: ['default', 'warm-paper', 'terminal', 'terminal-one-dark'] },
            defaultValue: 'terminal-one-dark',
            userValue: 'warm-paper',
            effectiveValue: 'warm-paper',
            source: 'user',
            modified: true,
          }),
          makeField({
            path: 'ui.port',
            key: 'port',
            title: 'Listen port',
            control: 'integer',
            defaultValue: 7700,
            effectiveValue: 9123,
            source: 'cli',
            locked: true,
            lockReason: 'Set by --ui-port',
            reload: 'restart',
          }),
          makeField({
            path: 'ui.auth_token',
            key: 'auth_token',
            title: 'UI auth token',
            control: 'secret',
            source: 'env',
            locked: true,
            lockReason: 'Set by IMP_UI_TOKEN',
            secretState: { configured: true, source: 'env', sourceLabel: 'IMP_UI_TOKEN' },
            door: 'one-way',
          }),
        ],
      },
    ];
    const snap = makeSnapshot(sections);
    assert.equal(settingsMod.countModifiedFields(snap), 1);
    const modOnly = settingsMod.filterSettingsSections(sections, '', true);
    assert.equal(modOnly.length, 1);
    assert.deepEqual(modOnly[0]?.fields.map((f) => f.path), ['ui.theme']);
    const byQuery = settingsMod.filterSettingsSections(sections, 'ui.port', false);
    assert.deepEqual(byQuery[0]?.fields.map((f) => f.path), ['ui.port']);
    assert.deepEqual(settingsMod.extractEnumOptions(sections[0]!.fields[0]!.schema), ['default', 'warm-paper', 'terminal', 'terminal-one-dark']);
    assert.equal(settingsMod.formatThemeOptionLabel('terminal-one-dark'), 'Terminal One Dark (Atom)');
    assert.equal(settingsMod.formatThemeOptionLabel('terminal'), 'Terminal (Phosphor)');
    assert.notEqual(settingsMod.formatThemeOptionLabel('terminal-one-dark'), settingsMod.formatThemeOptionLabel('terminal'));
    assert.equal(settingsMod.formatThemeOptionLabel('custom-theme'), 'custom-theme');
    const permSchema = {
      type: 'string',
      enum: ['auto_allow_read_only', 'always_ask', 'auto_allow_in_workspace'],
      'x-enum-labels': {
        auto_allow_read_only: 'Auto-allow read-only',
        always_ask: 'Always ask',
        auto_allow_in_workspace: 'Auto-allow in workspace',
      },
    };
    assert.equal(settingsMod.formatEnumOptionLabel(permSchema, 'auto_allow_read_only'), 'Auto-allow read-only');
    assert.equal(settingsMod.formatEnumOptionLabel(permSchema, 'always_ask'), 'Always ask');
    assert.equal(settingsMod.formatEnumOptionLabel(permSchema, 'auto_allow_in_workspace'), 'Auto-allow in workspace');
    assert.equal(settingsMod.formatEnumOptionLabel(permSchema, 'unknown'), 'unknown');
    assert.equal(settingsMod.formatEnumOptionLabel(permSchema, 'toString'), 'toString');

    // Provenance badges cover user, cli, env, role, bundle_default, and default cleanly.
    assert.ok(settingsMod.provenanceBadgeSpec(sections[0]!.fields[0]!) !== null);
    const cliBadge = settingsMod.provenanceBadgeSpec(sections[0]!.fields[1]!);
    assert.ok(cliBadge !== null && /--ui-port|cli/i.test(cliBadge.label));
    const envBadge = settingsMod.provenanceBadgeSpec(sections[0]!.fields[2]!);
    assert.ok(envBadge !== null && /IMP_UI_TOKEN|env/i.test(envBadge.label));

    // Per-key sparse `record_map` helpers (preserves sibling `[REDACTED]` secrets & comments).
    assert.equal(settingsMod.formatSettingLeafPath('models.gemini.headers', 'X-Client'), 'models.gemini.headers.X-Client');
    assert.equal(
      settingsMod.formatSettingLeafPath('ui.shortcuts.bindings', 'workbench.view.settings'),
      'ui.shortcuts.bindings."workbench.view.settings"',
    );
    assert.equal(
      settingsMod.formatSettingLeafPath('models.entries', 'gemini:"fast"'),
      'models.entries."gemini:\\"fast\\""',
    );
    assert.equal(settingsMod.containsRedactedPlaceholder({ Authorization: '[REDACTED]', Accept: 'application/json' }), true);
    assert.equal(settingsMod.containsRedactedPlaceholder({ nested: [{ ok: 'value' }] }), false);
    assert.deepEqual(
      settingsMod.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'string' } }, 'hello'),
      { ok: true, value: 'hello' },
    );
    assert.equal(
      settingsMod.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'string' } }, '[REDACTED]').ok,
      false,
    );
    assert.deepEqual(
      settingsMod.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'integer' } }, '42'),
      { ok: true, value: 42 },
    );
    assert.deepEqual(
      settingsMod.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'boolean' } }, 'true'),
      { ok: true, value: true },
    );
    assert.deepEqual(
      settingsMod.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'object' } }, '{"timeout_secs":30}'),
      { ok: true, value: { timeout_secs: 30 } },
    );
    assert.equal(
      settingsMod.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'object' } }, '{"api_key":"[REDACTED]"}').ok,
      false,
    );

    // Secret scrubbing strips tokens from text and URLs without false-positive scrubbing of normal words.
    const dirty =
      'Failed in skills_dir/skill_name (sketchbook) with Bearer sk-live-abcdef0123456789, ghp_1234567890ab, AIzaSyA1234567890, and api_key="sk-test-secret-9999"';
    const clean = feedbackMod.scrubSecrets(dirty);
    assert.equal(clean.includes('sk-live-abcdef0123456789'), false);
    assert.equal(clean.includes('ghp_1234567890ab'), false);
    assert.equal(clean.includes('AIzaSyA1234567890'), false);
    assert.equal(clean.includes('sk-test-secret-9999'), false);
    assert.equal(clean.includes('skills_dir/skill_name (sketchbook)'), true);
    const cleanUrl = feedbackMod.sanitizeFeedbackUrl('http://127.0.0.1:7700/?view=settings&token=supersecret123&auth_token=xyz');
    assert.equal(cleanUrl.includes('supersecret123'), false);
    assert.equal(cleanUrl.includes('xyz'), false);
    assert.ok(cleanUrl.includes('view=settings'));
  });

  it('7. passes static architectural hygiene gates across packages/workbench/ui/*.{ts,css} & default.layout.json', () => {
    const tsFiles = readdirSync(WB_UI).filter((f) => f.endsWith('.ts')).sort();
    const cssFiles = readdirSync(WB_UI).filter((f) => f.endsWith('.css')).sort();
    assert.deepEqual(tsFiles, ['approvals.ts', 'aux_views.ts', 'boot.ts', 'bottombar.ts', 'cloud_launcher.ts', 'construct_host.ts', 'direct_store.ts', 'direct_store_ops.ts', 'drafts.ts', 'feedback.ts', 'frame_host.ts', 'index.ts', 'ios_shell_warm.ts', 'mentions.ts', 'native_intake.ts', 'offline_cache.ts', 'omnibox.ts', 'omnibox_bar.ts', 'pages.ts', 'profile_settings.ts', 'provider_onboarding.ts', 'push_client.ts', 'servers_host.ts', 'settings.ts', 'shell.ts', 'spaces_settings.ts', 'sync_engine.ts', 'topbar.ts', 'versions.ts']);
    assert.deepEqual(cssFiles, ['bottombar.css', 'feedback.css', 'omnibox.css', 'settings.css', 'shell.css', 'topbar.css']);

    for (const file of tsFiles) {
      const src = readFileSync(resolve(WB_UI, file), 'utf8');
      assert.equal(/attachShadow|shadowRoot/.test(src), false, `${file}: forbidden Shadow DOM`);
      assert.equal(/\.innerHTML\b|\.outerHTML\s*=|insertAdjacentHTML|document\.write/.test(src), false, `${file}: forbidden HTML sink`);
      assert.equal(/\beval\s*\(|new\s+Function\b/.test(src), false, `${file}: forbidden dynamic code`);
      assert.equal(/@ts-(?:ignore|expect-error|nocheck)/.test(src), false, `${file}: forbidden @ts-* suppression`);
      assert.equal(/:\s*any\b|<any>|as\s+any\b/.test(src), false, `${file}: forbidden any type`);
      assert.equal(/setAttribute\(\s*['"]style['"]|\.cssText\b/.test(src), false, `${file}: forbidden CSP-unsafe inline style attr`);
      assert.equal(/(?<!\/api\/)(?:packages|plugins)\/(?!workbench)/.test(src), false, `${file}: forbidden cross-plugin import`);
      // Lazy annotator invariant: ONLY `feedback.ts` may reference `canvas_annotator`, and ONLY via dynamic `import()`.
      if (file !== 'feedback.ts') {
        assert.equal(/@imp\/components\/canvas_annotator|canvas_annotator\.js/.test(src), false, `${file}: must not eagerly import canvas_annotator`);
      } else {
        assert.equal(/^import\s+(?!type\b).*canvas_annotator/m.test(src), false, 'feedback.ts: canvas_annotator must be lazy dynamic import()');
        assert.equal(/import\('@imp\/components\/canvas_annotator'\)/.test(src), true, 'feedback.ts: missing lazy import()');
        const distJs = readFileSync(resolve(WB_UI, 'dist/feedback.js'), 'utf8');
        assert.equal(/^import\s+.*canvas_annotator/m.test(distJs), false, 'dist/feedback.js: must have zero eager canvas_annotator import');
        assert.equal(/import\('@imp\/components\/canvas_annotator\.js'\)/.test(distJs), true, 'dist/feedback.js: missing lazy import()');
      }
    }

    for (const file of cssFiles) {
      const css = readFileSync(resolve(WB_UI, file), 'utf8');
      assert.equal(/#[0-9a-fA-F]{3,8}\b/.test(css), false, `${file}: forbidden raw hex color (use --imp-* tokens)`);
      assert.equal(/\brgba?\s*\(|\bhsla?\s*\(/.test(css), false, `${file}: forbidden raw rgb/hsl color (use --imp-* tokens)`);
      assert.equal(/!important/.test(css), false, `${file}: forbidden !important`);
    }
    const omniTs = readFileSync(resolve(WB_UI, 'omnibox.ts'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '').replace(/^\s*\/\/.*$/gm, '');
    const omniCss = readFileSync(resolve(WB_UI, 'omnibox.css'), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    assert.match(omniTs, /createElement\(\s*'imp-popover'\s*\)/, 'attach picker must use canonical <imp-popover>');
    assert.doesNotMatch(omniTs, /setAttribute\(\s*['"]popover['"]|\b(?:showPopoverSafe|hidePopoverSafe)\b/, 'attach picker must not manage raw popover="manual"');
    assert.doesNotMatch(omniCss, /\.imp-wb-attach-picker\s*\{[^}]*position\s*:\s*fixed\b/, 'attach picker must inherit positioning from <imp-popover>');

    const defaultLayout = JSON.parse(readFileSync(resolve(WB_UI, 'layouts/default.layout.json'), 'utf8')) as {
      document: {
        params: Record<string, { default: string; url: boolean }>;
        root: { children: Array<{ id: string; children?: Array<{ id: string }> }> };
      };
    };
    assert.deepEqual(Object.keys(defaultLayout.document.params), ['view']);
    assert.equal(defaultLayout.document.params['view']?.default, '');
    assert.equal(defaultLayout.document.params['view']?.url, true);
    const viewsNode = defaultLayout.document.root.children.find((c) => c.id === 'views');
    assert.deepEqual(viewsNode?.children?.map((c) => c.id), ['settings']);

    // Verify clients/web/dist/asset_manifest.json remains 100% free of plugin assets.
    const manifest = JSON.parse(readFileSync(resolve(REPO_ROOT, 'clients/web/dist/asset_manifest.json'), 'utf8')) as {
      assets: Record<string, unknown>;
    };
    for (const key of Object.keys(manifest.assets)) {
      assert.equal(key.startsWith('ui/'), true, `unexpected manifest key ${key}`);
      assert.equal(key.includes('workbench'), false, `plugin key leaked into clients/web/dist/asset_manifest.json: ${key}`);
    }
  });

  it('8. guards onAuthRequired via /api/auth/status: 0 reload on non-auth 403 or stale SharedWorker latch, 1-shot reload on 401/unauthenticated', async () => {
    const { createStoreTransport } = await import('../../../../clients/web/core/host/dist/store.js');
    const { createSseMuxHub } = await import('../../../../clients/web/core/host/dist/sse_worker.js');
    const flush = () => new Promise<void>((r) => setTimeout(r, 15));
    const jsonResp = (status: number, body: unknown) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });

    // (a) Non-auth 403 (e.g. CSRF mismatch on POST /api/read while session is authenticated):
    //     0 reloads and at most 1 resumeAuth() even across repeated 403 responses.
    {
      const ac = new AbortController();
      let reloads = 0;
      let resumes = 0;
      let tr!: ReturnType<typeof createStoreTransport>;
      const fx: typeof fetch = async (input) => {
        const u = String(input);
        if (u.endsWith('/api/auth/status')) return jsonResp(200, { auth_required: false, authenticated: true });
        return jsonResp(403, { error: 'forbidden cross-origin request' });
      };
      const onAuthRequired = wb.createAuthRequiredHandler({
        signal: ac.signal,
        fetchFn: fx,
        reload: () => { reloads++; },
        resumeAuth: () => { resumes++; tr.resumeAuth(); },
      });
      tr = createStoreTransport({ signal: ac.signal, useSharedWorker: false, fetch: fx, onAuthRequired });
      for (let i = 0; i < 3; i++) {
        await assert.rejects(() => tr.read('default', { kind: 'nodes', tags: ['message'] }, ac.signal));
        await flush();
      }
      assert.equal(reloads, 0, 'non-auth 403 must never call location.reload()');
      assert.equal(resumes, 1, 'authenticated 403 recovery must call resumeAuth() at most once (no loop)');
      ac.abort();
    }

    // (b) Stale SharedWorker auth=true latch (Tab B hit 401, Tab A re-signs in while worker stays alive):
    //     Tab A gets 0 reloads, sends a single resumeAuth(), unlatches hub, and reaches `live`.
    {
      let authed = false;
      const streams: Array<{ onopen: (() => void) | null; onerror: (() => void) | null; close(): void }> = [];
      const hub = createSseMuxHub({
        heartbeatMs: 0,
        baseDelayMs: 10,
        probeAuth: async () => !authed,
        createEventSource: () => {
          const es = {
            onopen: null as (() => void) | null,
            onerror: null as (() => void) | null,
            addEventListener() {},
            close() {},
          };
          streams.push(es);
          queueMicrotask(() => { if (authed) es.onopen?.(); else es.onerror?.(); });
          return es;
        },
      });
      const ports: Array<{ close(): void }> = [];
      const makeWorker = () => {
        const ch = new MessageChannel();
        ports.push(ch.port1, ch.port2);
        hub.attachPort(ch.port1 as unknown as Parameters<typeof hub.attachPort>[0]);
        return { port: ch.port2, onerror: null };
      };
      const tabBAc = new AbortController();
      const tabAAc = new AbortController();
      try {
        // Tab B subscribes while unauthenticated -> latches hub into auth=true.
        const tabB = createStoreTransport({ signal: tabBAc.signal, createSharedWorker: makeWorker as never, fetch: async () => jsonResp(401, {}) });
        const tabBStates: string[] = [];
        tabB.connect({ storeId: 'default', sinceSeq: 0 }, (e) => { if (e.kind === 'status') tabBStates.push(e.state); }, tabBAc.signal);
        await flush();
        assert.ok(tabBStates.includes('auth_required'), 'Tab B should latch worker into auth_required');

        // Tab A signs back in and mounts while hub is still latched at auth=true.
        authed = true;
        let tabAReloads = 0;
        let tabATr!: ReturnType<typeof createStoreTransport>;
        const tabAFx: typeof fetch = async () => jsonResp(200, { auth_required: true, authenticated: true });
        tabATr = createStoreTransport({
          signal: tabAAc.signal,
          createSharedWorker: makeWorker as never,
          fetch: tabAFx,
          onAuthRequired: wb.createAuthRequiredHandler({
            signal: tabAAc.signal,
            fetchFn: tabAFx,
            reload: () => { tabAReloads++; },
            resumeAuth: () => tabATr.resumeAuth(),
          }),
        });
        const tabAStates: string[] = [];
        tabATr.connect({ storeId: 'default', sinceSeq: 0 }, (e) => { if (e.kind === 'status') tabAStates.push(e.state); }, tabAAc.signal);
        await flush();
        await flush();
        assert.equal(tabAReloads, 0, 'stale SharedWorker auth latch must never reload an authenticated tab');
        assert.equal(tabAStates.at(-1), 'live', `expected Tab A to recover to live, got ${JSON.stringify(tabAStates)}`);

        // Subsequent authenticated Tab C connects to the unlatched worker directly in `live` with 0 auth_required events.
        const tabCAc = new AbortController();
        const tabCStates: string[] = [];
        const tabC = createStoreTransport({ signal: tabCAc.signal, createSharedWorker: makeWorker as never, fetch: tabAFx });
        tabC.connect({ storeId: 'default', sinceSeq: 0 }, (e) => { if (e.kind === 'status') tabCStates.push(e.state); }, tabCAc.signal);
        await flush();
        assert.deepEqual(tabCStates, ['live']);
        tabCAc.abort();
      } finally {
        tabAAc.abort();
        tabBAc.abort();
        hub.dispose();
        for (const p of ports) p.close();
      }
    }

    // (c) Genuinely unauthenticated session (both JSON `{auth_required:true, authenticated:false}` and HTTP 401),
    //     plus network error / non-auth 403 on probe.
    for (const [label, resp, expectedReloads] of [
      ['json unauthenticated', () => jsonResp(200, { auth_required: true, authenticated: false }), 1],
      ['http 401', () => jsonResp(401, { error: 'unauthorized' }), 1],
      ['http 403 proxy', () => jsonResp(403, { error: 'forbidden' }), 0],
      ['network throw', () => { throw new Error('ECONNREFUSED'); }, 0],
    ] as const) {
      const ac = new AbortController();
      let reloads = 0;
      let resumes = 0;
      const h = wb.createAuthRequiredHandler({
        signal: ac.signal,
        fetchFn: (async () => resp()) as typeof fetch,
        reload: () => { reloads++; },
        resumeAuth: () => { resumes++; },
      });
      h();
      h();
      await flush();
      if (expectedReloads === 1) {
        h();
        await flush();
      }
      assert.equal(reloads, expectedReloads, `${label}: reloads`);
      assert.equal(resumes, 0, `${label}: resumes`);
      ac.abort();
    }
  });

  it('9. enforces omnibox opt-in gating, layout label/route hygiene, iconful slash aliases & concise single-line placeholders (task-6240 R1, task-6264, task-40, task-311)', () => {
    assert.equal(wb.OMNI_PLACEHOLDER, 'Message \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @');
    assert.ok(wb.OMNI_PLACEHOLDER.length <= 32 && !wb.OMNI_PLACEHOLDER.includes('\n'), 'omni placeholder must stay succinct single-line');
    assert.equal(wb.THREAD_PLACEHOLDER, 'Reply \u00b7 ? \u00b7 > \u00b7 # \u00b7 / \u00b7 @');
    for (const sym of ['?', '>', '#', '/', '@']) {
      assert.ok(wb.OMNI_PLACEHOLDER.includes(sym), `omni placeholder must reveal ${sym}`);
      assert.ok(wb.THREAD_PLACEHOLDER.includes(sym), `thread placeholder must reveal ${sym}`);
    }
    for (const removed of [':']) {
      assert.equal(wb.OMNI_PLACEHOLDER.includes(removed), false, `omni placeholder must not advertise ${removed}`);
      assert.equal(wb.THREAD_PLACEHOLDER.includes(removed), false, `thread placeholder must not advertise ${removed}`);
    }

    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    const omniSrc = readFileSync(resolve(WB_UI, 'omnibox.ts'), 'utf8');

    // CORE_SLASH_ALIASES stays strictly shell-owned (zero sibling plugin names); page & plugin aliases carry dynamic requiresPlugin.
    const coreAliasMatch = shellSrc.match(/const CORE_SLASH_ALIASES[\s\S]*?\n\];/);
    assert.ok(coreAliasMatch, 'CORE_SLASH_ALIASES block must exist');
    const aliasBlock = coreAliasMatch![0];
    assert.ok(aliasBlock.includes("slash: 'motion'"), 'CORE_SLASH_ALIASES must include /motion');
    assert.ok(aliasBlock.includes("requiresPlugin: 'feedback'"), 'feedback alias must declare requiresPlugin');
    for (const sibling of ['swarm', 'tasks', 'flywheel', 'models']) {
      assert.equal(aliasBlock.includes(`'${sibling}'`), false, `CORE_SLASH_ALIASES must not hardcode ${sibling}`);
    }
    assert.ok(shellSrc.includes('requiresPlugin: page.plugin'), 'dynamic page slash aliases must stamp requiresPlugin: page.plugin');

    // Opt-in boundary: non-opted-in plugins cannot register omnibox providers or expose commands in omnibox.
    assert.ok(shellSrc.includes('entry.omnibox?.enabled === true'), 'shell.ts must enforce omnibox.enabled === true');
    assert.ok(shellSrc.includes(': () => () => {}'), 'shell.ts must no-op omnibox providers for non-opted-in plugins');
    assert.ok(shellSrc.includes('omnibox: false'), 'shell.ts must clamp expose.omnibox=false for non-opted-in plugin commands');
    assert.ok(shellSrc.includes("badge: 'Layout'"), 'layout items must use clean Layout badge');
    assert.equal(/label:\s*`Layout:\s*\$\{title\}`/.test(shellSrc), false, 'layout labels must not duplicate "Layout: " prefix');
    assert.ok(shellSrc.includes("id: 'workbench.omnibox.layouts',\n    triggers: ['?'],"), 'layout provider must fold into ? general search only');
    assert.ok(shellSrc.includes("id: 'workbench.omnibox.go',\n    triggers: ['>'],"), 'workbench must register > Go provider');
    assert.ok(shellSrc.includes('pageSearch.tagProvider'), 'workbench must register # Tags provider');
    const omniBarSrc = readFileSync(resolve(WB_UI, 'omnibox_bar.ts'), 'utf8');
    assert.ok(
      omniBarSrc.includes("const PAGE_TAGS_PROVIDER_ID = 'workbench.omnibox.tags'")
        && omniSrc.includes('PAGE_TAGS_PROVIDER_ID'),
      'omnibox must expose workbench.omnibox.tags',
    );
    assert.equal(shellSrc.includes("triggerLabels: { ':':"), false, 'layout provider must not register legacy : jump label');
    assert.ok(shellSrc.includes("omnibox.element.openBrowse('?')"), 'workbench.omnibox.focus must open ? browse on empty draft');
    assert.ok(shellSrc.includes("'workbench.motion.set'"), 'shell.ts must register workbench.motion.set');

    // Slash provider exposes aliases in ? search and / commands, filters disabled plugins, and avoids multi-alias args leakage.
    assert.ok(omniSrc.includes("triggers: ['?', '/']"), 'slashProvider must register strictly ? and / triggers');
    assert.ok(omniSrc.includes('if (exactSlashMode && hasSpace && spec.slash !== head) continue;'), 'slash args must only match their head command');
    assert.ok(omniSrc.includes('box.openAndFocus();'), 'openCommandStep must reopen/focus modal palette');
  });

  it('10. removes legacy draggable feedback FAB APIs/CSS and mounts a fixed top-right topbar feedback button (task-13)', async () => {
    const { signal } = await import('@imp/core/reactive');

    // Legacy floating/draggable FAB exports and CSS rules are gone.
    const wbRec = wb as unknown as Record<string, unknown>;
    for (const removed of [
      'FEEDBACK_FAB_ID',
      'FEEDBACK_FAB_STORAGE_KEY',
      'FEEDBACK_FAB_SIZE_PX',
      'FEEDBACK_FAB_MARGIN_PX',
      'FEEDBACK_FAB_DRAG_THRESHOLD_PX',
      'FEEDBACK_FAB_NUDGE_PX',
      'DEFAULT_FEEDBACK_FAB_ANCHOR',
      'parseFeedbackFabAnchor',
      'clampFeedbackFabPosition',
      'resolveFeedbackFabPosition',
      'anchorFromFeedbackFabPosition',
      'mountWorkbenchFeedbackFab',
      'makeBugFabIcon',
    ]) {
      assert.equal(wbRec[removed], undefined, `legacy export ${removed} must be deleted`);
    }
    assert.equal(feedbackMod.FEEDBACK_BUTTON_ID, 'imp-wb-feedback-btn');
    assert.equal(feedbackMod.FEEDBACK_DIALOG_ID, 'workbench-feedback-dialog');

    const fbCss = readFileSync(resolve(WB_UI, 'feedback.css'), 'utf8');
    assert.equal(fbCss.includes('imp-wb-feedback-fab'), false, 'legacy FAB CSS must be deleted');
    assert.equal(fbCss.includes('data-dragging'), false, 'legacy FAB drag CSS must be deleted');
    assert.equal(fbCss.includes('data-touch-anim'), false, 'legacy FAB touch-drag CSS must be deleted');
    const fbSrc = readFileSync(resolve(WB_UI, 'feedback.ts'), 'utf8');
    assert.equal(fbSrc.includes('impromptu.feedback.fab.pos.v1'), false, 'legacy FAB localStorage key must be deleted');
    const topbarCss = readFileSync(resolve(WB_UI, 'topbar.css'), 'utf8');
    assert.match(topbarCss, /@media\s*\(max-width:\s*768px\)\s*\{[\s\S]*?\.imp-wb-feedback-btn[\s\S]*?min-inline-size:\s*var\(--imp-touch-min\);[\s\S]*?min-block-size:\s*var\(--imp-touch-min\);/);

    // Minimal DOM double to verify lifecycle, omission when disabled, ordering, a11y, and rapid-click guard.
    type Listener = (ev: { type: string; detail: number; target: FakeEl; preventDefault: () => void }) => void;
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      children: FakeEl[] = [];
      parentNode: FakeEl | null = null;
      id = '';
      className = '';
      type = '';
      title = '';
      textContent = '';
      name = '';
      size = '';
      hidden = false;
      disabled = false;
      inert = false;
      tabIndex = 0;
      private readonly listeners = new Map<string, Set<Listener>>();
      constructor(tag: string, doc: FakeDoc) {
        this.tagName = tag.toUpperCase();
        this.ownerDocument = doc;
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      prepend(...nodes: FakeEl[]): void {
        for (let i = nodes.length - 1; i >= 0; i--) {
          const n = nodes[i]!;
          n.parentNode = this;
          this.children.unshift(n);
        }
      }
      append(...nodes: FakeEl[]): void {
        for (const n of nodes) {
          n.parentNode = this;
          this.children.push(n);
        }
      }
      appendChild(n: FakeEl): FakeEl { this.append(n); return n; }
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
      fireClick(detail = 1): boolean {
        let prevented = false;
        const ev = { type: 'click', detail, target: this, preventDefault: () => { prevented = true; } };
        for (const fn of [...(this.listeners.get('click') ?? [])]) fn(ev);
        return prevented;
      }
      allText(): string { return this.textContent + this.children.map((c) => c.allText()).join(''); }
    }
    class FakeDoc {
      readonly documentElement = { dir: 'ltr' };
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
      createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(tag, this); }
    }

    const doc = new FakeDoc();
    const root = doc.createElement('div');
    const enabled = signal(false);
    const open = signal(false);
    const opening = signal(false);
    const queuedCount = signal(0);
    const chord = signal('Ctrl+Shift+F');
    const updateAvailable = signal<string | null>(null);
    const ac = new AbortController();
    const calls: Array<{ source: string; id: string }> = [];
    let resolveOpen: (() => void) | null = null;

    wb.mountWorkbenchTopbar(root as unknown as HTMLElement, {
      view: signal('chat'),
      slots: signal([]),
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true }) } as unknown as import('@imp/core/dispatch').Dispatcher,
      signal: ac.signal,
      updateAvailable,
      feedback: {
        enabled,
        open,
        opening,
        queuedCount,
        chord,
        onOpen: (trigger, source) => {
          calls.push({ source, id: trigger.id });
          return new Promise<void>((r) => { resolveOpen = r; });
        },
      },
    });

    const right = root.children[0]!.children.find((c) => c.className === 'imp-wb-topbar-right')!;
    // Disabled initially -> feedback omitted from DOM; right cluster stays visible for always-visible reload-ui.
    assert.equal(right.children.length, 2);
    assert.equal(right.hidden, false);
    assert.equal(right.children[1]!.dataset['action'], 'reload-ui');
    assert.equal(right.children[1]!.hidden, false);

    // Enabled -> mounted at trailing end immediately right of reload-ui.
    enabled.value = true;
    assert.equal(right.hidden, false);
    assert.equal(right.children.length, 3);
    assert.equal(right.children[0]!.dataset['part'], 'top-status');
    assert.equal(right.children[1]!.dataset['action'], 'reload-ui');
    const fbBtn = right.children[2]!;
    assert.equal(fbBtn.tagName, 'BUTTON');
    assert.equal(fbBtn.type, 'button');
    assert.equal(fbBtn.id, 'imp-wb-feedback-btn');
    assert.equal(fbBtn.className, 'imp-wb-icon-btn imp-wb-feedback-btn');
    assert.equal(fbBtn.dataset['action'], 'open-feedback');
    assert.equal(fbBtn.dataset['slotId'], undefined, 'feedback button must not count as a nav/status slot');
    assert.equal(fbBtn.getAttribute('data-imp-preserve-overlays'), '');
    assert.equal(fbBtn.getAttribute('aria-haspopup'), 'dialog');
    assert.equal(fbBtn.getAttribute('aria-expanded'), 'false');
    assert.equal(fbBtn.getAttribute('aria-controls'), null);
    assert.equal(fbBtn.getAttribute('aria-label'), 'Send feedback');
    assert.equal(fbBtn.title, 'Send feedback (Ctrl+Shift+F)');
    assert.equal(fbBtn.allText().trim(), '');
    const svg = fbBtn.children[0]!;
    const pip = fbBtn.children[1]!;
    assert.equal(svg.tagName, 'SVG');
    assert.equal(svg.getAttribute('aria-hidden'), 'true');
    assert.equal(svg.getAttribute('stroke-width'), '1.5');
    assert.equal(pip.className, 'imp-wb-slot-pip');
    assert.equal(pip.hidden, true);

    // Queued count & empty chord update label/title/pip reactively.
    queuedCount.value = 2;
    chord.value = '';
    assert.equal(fbBtn.getAttribute('aria-label'), 'Send feedback (2 queued)');
    assert.equal(fbBtn.title, 'Send feedback (2 queued)');
    assert.equal(pip.hidden, false);
    queuedCount.value = 0;
    assert.equal(pip.hidden, true);

    // Rapid clicks while pending/opening are ignored and set aria-busy="true" (without disabling button).
    assert.equal(fbBtn.fireClick(1), true);
    assert.equal(fbBtn.getAttribute('aria-busy'), 'true');
    assert.equal(fbBtn.disabled, false);
    fbBtn.fireClick(1);
    fbBtn.fireClick(0);
    assert.deepEqual(calls, [{ source: 'pointer', id: 'imp-wb-feedback-btn' }]);
    resolveOpen!();
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(fbBtn.getAttribute('aria-busy'), null);

    // External opening signal (e.g. keyboard shortcut capture) also guards clicks & sets aria-busy.
    opening.value = true;
    assert.equal(fbBtn.getAttribute('aria-busy'), 'true');
    fbBtn.fireClick(0);
    assert.equal(calls.length, 1);
    opening.value = false;
    assert.equal(fbBtn.getAttribute('aria-busy'), null);

    // Open state updates aria-expanded/aria-controls/data-active and guards duplicate click.
    open.value = true;
    assert.equal(fbBtn.getAttribute('aria-expanded'), 'true');
    assert.equal(fbBtn.getAttribute('aria-controls'), 'workbench-feedback-dialog');
    assert.equal(fbBtn.dataset['active'], 'true');
    fbBtn.fireClick(1);
    assert.equal(calls.length, 1);
    open.value = false;
    assert.equal(fbBtn.getAttribute('aria-expanded'), 'false');
    assert.equal(fbBtn.getAttribute('aria-controls'), null);
    assert.equal(fbBtn.dataset['active'], 'false');

    // Keyboard activation (detail === 0) reports source='keyboard'.
    fbBtn.fireClick(0);
    assert.deepEqual(calls[1], { source: 'keyboard', id: 'imp-wb-feedback-btn' });
    resolveOpen!();
    await Promise.resolve();

    // Disabling detaches button cleanly; right cluster stays visible for always-visible reload-ui.
    updateAvailable.value = 'cafe1234';
    enabled.value = false;
    assert.equal(right.children.length, 2);
    assert.equal(fbBtn.parentNode, null);
    assert.equal(right.hidden, false);
    fbBtn.fireClick(1);
    assert.equal(calls.length, 2, 'detached feedback button ignores clicks');
    updateAvailable.value = null;
    assert.equal(right.hidden, false);
    assert.equal(right.children[1]!.hidden, false);
    ac.abort();
  });

  it('11. enforces CSS-only swap, persistent Refresh toast prompt, sticky per-build dismissal, offline/rollback clear, SW purge & /api/version resume (task-481)', async () => {
    const { signal } = await import('../../../../clients/web/core/dist/reactive.js');

    // (a) Composite `<non_css_8hex><css_8hex>` CSS-only detector.
    assert.equal(wb.isCssOnlyBuildChange('aaaa1111bbbb2222', 'aaaa1111cccc3333'), true);
    assert.equal(wb.isCssOnlyBuildChange('aaaa1111bbbb2222', 'dddd4444bbbb2222'), false);
    assert.equal(wb.isCssOnlyBuildChange('aaaa1111bbbb2222', 'aaaa1111bbbb2222'), false);
    assert.equal(wb.isCssOnlyBuildChange('short', 'aaaa1111cccc3333'), false);

    const makeMemStorage = (): Storage => {
      const m = new Map<string, string>();
      return {
        get length() { return m.size; },
        clear() { m.clear(); },
        getItem(k: string) { return m.get(k) ?? null; },
        key(i: number) { return [...m.keys()][i] ?? null; },
        removeItem(k: string) { m.delete(k); },
        setItem(k: string, v: string) { m.set(k, v); },
      };
    };

    // (b) CSS-only change swaps stylesheets in place with 0 reload, 0 toast, and 0 updateAvailable cue.
    {
      const storage = makeMemStorage();
      const updateAvailable = signal<string | null>(null);
      const swaps: string[] = [];
      const prompts: string[] = [];
      let reloads = 0;
      const ctrl = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        flushDraft: () => {},
        swapStylesheets: (v) => { swaps.push(v); },
        performReload: async () => { reloads++; },
        onPromptUpdate: (v) => { prompts.push(v); },
        updateAvailable,
        storage,
      });
      assert.equal(ctrl.handleServerBuild('aaaa1111cccc3333'), 'css_swapped');
      assert.deepEqual(swaps, ['aaaa1111cccc3333']);
      assert.deepEqual(prompts, []);
      assert.equal(reloads, 0);
      assert.equal(updateAvailable.value, null);
      assert.equal(ctrl.handleServerBuild('aaaa1111cccc3333'), 'noop');
      // Staged SW/iOS CSS-only build also swaps silently with 0 toast & 0 updateAvailable cue.
      assert.equal(ctrl.notifyStagedUpdate('aaaa1111dddd4444'), 'css_swapped');
      assert.deepEqual(swaps, ['aaaa1111cccc3333', 'aaaa1111dddd4444']);
      assert.deepEqual(prompts, []);
      assert.equal(reloads, 0);
      assert.equal(updateAvailable.value, null);
    }

    // (c) Non-CSS build change NEVER auto-reloads (even when idle): surfaces single persistent prompt,
    //     deduplicates across SSE + resume + SW, remembers sticky dismissal in memory & sessionStorage
    //     while keeping updateAvailable active, re-prompts only on a strictly newer build, and clears
    //     automatically on rollback to loadedBuildId.
    {
      const storage = makeMemStorage();
      const updateAvailable = signal<string | null>(null);
      const prompts: string[] = [];
      let clears = 0;
      let draftsFlushed = 0;
      let reloads = 0;
      const ctrl = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        flushDraft: () => { draftsFlushed++; },
        swapStylesheets: () => {},
        performReload: async () => { reloads++; return true; },
        onPromptUpdate: (v) => { prompts.push(v); },
        onClearUpdatePrompt: () => { clears++; },
        updateAvailable,
        storage,
      });
      // First report prompts once with 0 auto-reload.
      assert.equal(ctrl.handleServerBuild('dddd4444bbbb2222'), 'prompted');
      assert.equal(reloads, 0);
      assert.equal(draftsFlushed, 0);
      assert.equal(updateAvailable.value, 'dddd4444bbbb2222');
      assert.deepEqual(prompts, ['dddd4444bbbb2222']);

      // Repeated SSE + SW UPDATE_READY + generic sw-waiting deduplicate cleanly.
      assert.equal(ctrl.handleServerBuild('dddd4444bbbb2222'), 'prompted');
      assert.equal(ctrl.notifyStagedUpdate('dddd4444bbbb2222'), 'prompted');
      assert.equal(ctrl.notifyStagedUpdate('sw-waiting'), 'prompted');
      assert.deepEqual(prompts, ['dddd4444bbbb2222']);
      assert.equal(reloads, 0);

      // Dismissing suppresses future prompts for dddd4444bbbb2222 across resumes & sessionStorage,
      // while preserving updateAvailable for the topbar Reload dot.
      ctrl.dismissUpdate();
      assert.equal(clears, 1);
      assert.equal(storage.getItem(wb.DISMISSED_UPDATE_STORAGE_KEY), 'dddd4444bbbb2222');
      assert.equal(updateAvailable.value, 'dddd4444bbbb2222');
      assert.equal(ctrl.handleServerBuild('dddd4444bbbb2222'), 'dismissed');
      assert.equal(ctrl.notifyStagedUpdate('dddd4444bbbb2222'), 'dismissed');
      assert.equal(ctrl.notifyStagedUpdate('sw-waiting'), 'dismissed');
      assert.deepEqual(prompts, ['dddd4444bbbb2222']);

      // Fresh controller sharing sessionStorage in the same tab keeps dddd4444bbbb2222 dismissed.
      const updateAvailable2 = signal<string | null>(null);
      const prompts2: string[] = [];
      const ctrl2 = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        flushDraft: () => {},
        swapStylesheets: () => {},
        performReload: async () => {},
        onPromptUpdate: (v) => { prompts2.push(v); },
        updateAvailable: updateAvailable2,
        storage,
      });
      assert.equal(ctrl2.handleServerBuild('dddd4444bbbb2222'), 'dismissed');
      assert.deepEqual(prompts2, []);
      assert.equal(updateAvailable2.value, 'dddd4444bbbb2222');

      // Strictly newer build re-prompts immediately.
      assert.equal(ctrl.handleServerBuild('eeee5555bbbb2222'), 'prompted');
      assert.deepEqual(prompts, ['dddd4444bbbb2222', 'eeee5555bbbb2222']);
      assert.equal(updateAvailable.value, 'eeee5555bbbb2222');

      // Stale in-flight SW precache for an older build must NOT clobber the newer server build
      // or clear its active prompt; only the matching newer build is accepted as staged.
      assert.equal(ctrl.notifyStagedUpdate('dddd4444bbbb2222'), 'noop');
      assert.equal(updateAvailable.value, 'eeee5555bbbb2222');
      assert.equal(clears, 1);
      assert.deepEqual(prompts, ['dddd4444bbbb2222', 'eeee5555bbbb2222']);
      assert.equal(ctrl.notifyStagedUpdate('eeee5555bbbb2222'), 'prompted');
      assert.equal(updateAvailable.value, 'eeee5555bbbb2222');

      // Rollback to loaded build auto-clears both prompt and updateAvailable.
      assert.equal(ctrl.handleServerBuild('aaaa1111bbbb2222'), 'noop');
      assert.equal(updateAvailable.value, null);
      assert.equal(clears, 2);

      // Once running the newer build, stale sessionStorage dismissal for that build is cleared.
      const ctrl3 = wb.createHotReloadController({
        loadedBuildId: 'dddd4444bbbb2222',
        hasExplicitLoadedId: true,
        flushDraft: () => {},
        swapStylesheets: () => {},
        performReload: async () => {},
        updateAvailable: signal<string | null>(null),
        storage,
      });
      assert.equal(ctrl3.handleServerBuild('dddd4444bbbb2222'), 'noop');
      assert.equal(storage.getItem(wb.DISMISSED_UPDATE_STORAGE_KEY), null);
    }

    // (d) Manual Refresh flushes drafts and reloads on demand; offline suppresses prompts and
    //     releases reloading lock when performReload returns false.
    {
      const storage = makeMemStorage();
      const updateAvailable = signal<string | null>(null);
      const prompts: string[] = [];
      let clears = 0;
      let offline = false;
      let draftsFlushed = 0;
      let reloads = 0;
      const ctrl = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        isOffline: () => offline,
        flushDraft: () => { draftsFlushed++; },
        swapStylesheets: () => {},
        performReload: async () => { reloads++; return !offline; },
        onPromptUpdate: (v) => { prompts.push(v); },
        onClearUpdatePrompt: () => { clears++; },
        updateAvailable,
        storage,
      });
      assert.equal(ctrl.handleServerBuild('eeee5555bbbb2222'), 'prompted');
      assert.equal(reloads, 0);
      assert.equal(updateAvailable.value, 'eeee5555bbbb2222');

      // Going offline clears any open toast and ignores offline update reports.
      offline = true;
      ctrl.handleOffline();
      assert.equal(clears, 1);
      assert.equal(ctrl.handleServerBuild('ffff6666bbbb2222'), 'noop');
      assert.equal(ctrl.notifyStagedUpdate('ffff6666bbbb2222'), 'noop');
      assert.deepEqual(prompts, ['eeee5555bbbb2222']);

      // Offline manualReload returns false so a later online Refresh is not stuck locked.
      await ctrl.manualReload();
      assert.equal(draftsFlushed, 1);
      assert.equal(reloads, 1);
      offline = false;
      await ctrl.manualReload();
      assert.equal(draftsFlushed, 2);
      assert.equal(reloads, 2);
    }

    // (e) clearSwCachesAndReload purges imp-sw-v1:* caches, calls SW update + CLEAR_CACHES, and reloads.
    {
      const deleted: string[] = [];
      const posted: unknown[] = [];
      let updated = 0;
      let reloads = 0;
      const fakeCaches = {
        keys: async () => ['imp-sw-v1:ver:1111', 'imp-sw-v1:immutable', 'other-app-v1'],
        delete: async (k: string) => { deleted.push(k); return true; },
      } as unknown as CacheStorage;
      const fakeController = {
        postMessage: (m: unknown, ports?: MessagePort[]) => {
          posted.push(m);
          ports?.[0]?.postMessage({ type: 'CACHES_CLEARED', ok: true, deleted: 2 });
        },
      };
      const fakeSw = {
        controller: fakeController,
        getRegistrations: async () => [
          {
            active: fakeController,
            update: async () => { updated++; },
          },
        ],
      } as unknown as ServiceWorkerContainer;
      await wb.clearSwCachesAndReload({
        caches: fakeCaches,
        serviceWorker: fakeSw,
        reload: () => { reloads++; },
      });
      assert.deepEqual(deleted, ['imp-sw-v1:ver:1111', 'imp-sw-v1:immutable']);
      assert.equal(updated, 1);
      assert.ok(posted.some((m) => (m as { type?: string }).type === 'CLEAR_CACHES'));
      assert.equal(reloads, 1);
    }

    // (f) checkVersionOnResume prompts (never auto-reloads) on newer uiBuildId, respects sticky
    //     dismissal across future resumes, skips when offline, and throttles rapid calls.
    {
      const storage = makeMemStorage();
      const updateAvailable = signal<string | null>(null);
      const prompts: string[] = [];
      let reloads = 0;
      let fetches = 0;
      let offline = false;
      let clock = 10_000;
      const ctrl = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        isOffline: () => offline,
        flushDraft: () => {},
        swapStylesheets: () => {},
        performReload: async () => { reloads++; },
        onPromptUpdate: (v) => { prompts.push(v); },
        updateAvailable,
        storage,
        now: () => clock,
        fetchVersion: async () => {
          fetches++;
          return { uiBuildId: 'ffff6666bbbb2222', cssBuildId: 'bbbb2222bbbb2222' };
        },
      });
      const outcome = await ctrl.checkVersionOnResume();
      assert.equal(fetches, 1);
      assert.equal(outcome, 'prompted');
      assert.equal(reloads, 0, 'foreground resume must never auto-reload');
      assert.deepEqual(prompts, ['ffff6666bbbb2222']);
      assert.equal(updateAvailable.value, 'ffff6666bbbb2222');
      clock += 100;
      assert.equal(await ctrl.checkVersionOnResume(), 'noop');
      assert.equal(fetches, 1);

      ctrl.dismissUpdate();
      clock += 2_000;
      assert.equal(await ctrl.checkVersionOnResume(), 'dismissed');
      assert.equal(fetches, 2);
      assert.deepEqual(prompts, ['ffff6666bbbb2222'], 'dismissed build must stay suppressed on future resumes');
      assert.equal(updateAvailable.value, 'ffff6666bbbb2222', 'topbar dot stays active after dismissal');

      offline = true;
      clock += 2_000;
      assert.equal(await ctrl.checkVersionOnResume(), 'noop');
      assert.equal(fetches, 2, 'offline resume skips /api/version fetch');
    }
  });

  it('12. enforces mobile detail back-chrome subtraction, aria-disabled back button & cold deep-link detail routes (task-6324)', () => {
    const uiDir = resolve(HERE, '..');
    const repoRoot = resolve(HERE, '../../../..');
    const bottombarSrc = readFileSync(resolve(uiDir, 'bottombar.ts'), 'utf8');
    const topbarSrc = readFileSync(resolve(uiDir, 'topbar.ts'), 'utf8');
    const shellSrc = readFileSync(resolve(uiDir, 'shell.ts'), 'utf8');
    const agentsCss = readFileSync(resolve(repoRoot, 'packages/swarm/ui/agents.css'), 'utf8');
    const agentsPetSrc = readFileSync(resolve(repoRoot, 'packages/swarm/ui/agents_pet.ts'), 'utf8');
    const quotaCss = readFileSync(resolve(repoRoot, 'packages/models/ui/quota.css'), 'utf8');
    const quotaDrawerSrc = readFileSync(resolve(repoRoot, 'packages/models/ui/quota_drawer.ts'), 'utf8');

    assert.match(topbarSrc, /backBtn\.setAttribute\('aria-disabled',\s*canBack \? 'false' : 'true'\)/);
    assert.doesNotMatch(bottombarSrc, /workbench\.nav\.back|canGoBack|arrow-left/);
    assert.match(shellSrc, /hasDetailRoute/);
    assert.match(shellSrc, /isPageDetailOpen\(pg,\s*p\)/);
    assert.match(shellSrc, /pg\.unwindParams/);
    assert.deepEqual(TEST_PAGES.byId.get('quota')?.unwindParams, ['focus', 'pool', 'model']);
    assert.deepEqual(wb.SETTINGS_PAGE_DESCRIPTOR.unwindParams, ['section']);
    assert.match(agentsCss, /@media\s*\(max-width:\s*47\.99rem\)[\s\S]*?\.swarm-agent-detail > imp-stack\s*\{[^}]*padding-block-start:\s*var\(--imp-space-2\)/);
    assert.match(agentsCss, /@media\s*\(max-width:\s*47\.99rem\)[\s\S]*?\.swarm-agent-detail > imp-stack > nav\s*\{\s*display:\s*none;\s*\}/);
    assert.match(agentsPetSrc, /agent:\s*'',\s*\n\s*focus:\s*''/);
    assert.match(quotaCss, /:scope\[data-detail-open='true'\] > :not\(imp-models-quota-drawer\)\s*\{\s*display:\s*none;\s*\}/);
    assert.match(quotaCss, /:scope\[data-mobile-docked='true'\] > imp-drawer\[pin='docked'\] > \.imp-drawer-head/);
    assert.match(quotaDrawerSrc, /resolveViewportTier/);
  });

  it('12b. enforces unified full-bleed scroll planes, --imp-surface-2 primary panes, 16px gutters & reserve-bottom clearance (task-218)', () => {
    const readCss = (rel: string): string =>
      readFileSync(resolve(REPO_ROOT, rel), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const listCss = readCss('clients/web/components/list.css');
    const shellCss = readCss('packages/workbench/ui/shell.css');
    const bottombarCss = readCss('packages/workbench/ui/bottombar.css');
    const settingsCss = readCss('packages/workbench/ui/settings.css');
    const agentsCss = readCss('packages/swarm/ui/agents.css');
    const feedCss = readCss('packages/swarm/ui/feed.css');
    const threadCss = readCss('packages/swarm/ui/thread.css');
    const tasksCss = readCss('packages/tasks/ui/tasks.css');
    const flywheelCss = readCss('packages/flywheel/ui/flywheel.css');
    const quotaCss = readCss('packages/models/ui/quota.css');

    // <imp-list> is a chromeless full-bleed scroller matching <imp-scroll>/<imp-feed>.
    const listScope = /@scope\s*\(imp-list\)\s*\{\s*:scope\s*\{([^}]*)\}/.exec(listCss)?.[1] ?? '';
    assert.match(listScope, /border:\s*0;/);
    assert.match(listScope, /background-color:\s*transparent;/);
    assert.match(listScope, /scrollbar-gutter:\s*stable;/);
    assert.match(listScope, /scroll-padding-block-end:\s*var\(--imp-reserve-bottom,\s*0px\);/);

    // Dynamic primary Workbench page panes share --imp-surface-2 (zero hardcoded sibling pane IDs); shared .imp-wb-page-split handles detail panes.
    assert.doesNotMatch(shellCss, /#(?:pane-agents|pane-feed|pane-thread|pane-tasks|pane-task-detail|chat|tasks|flywheel|quota|agents)\b/);
    assert.match(
      shellCss,
      /\.imp-wb-page-pane,\s*\.imp-wb-page-split > imp-pane\[data-page-role='primary'\]\s*\{\s*background:\s*var\(--imp-surface-2\);\s*\}/,
    );
    assert.match(
      shellCss,
      /\.imp-wb-page-split > imp-pane\[data-page-role='detail'\]\s*\{\s*background:\s*var\(--imp-surface-1\);\s*\}/,
    );
    assert.match(shellCss, /\.imp-wb-views \.imp-wb-slot > \*\s*\{[^}]*inline-size:\s*100%;[^}]*block-size:\s*100%;/s);
    assert.match(shellCss, /\.imp-wb-page-split > imp-pane\[data-page-role='detail'\] \.imp-wb-slot > \*\s*\{\s*border-inline-start:\s*0;\s*\}/);
    assert.match(
      shellCss,
      /\.imp-wb-page-split\[data-mobile-detail='true'\] > imp-pane\[data-page-role='detail'\]\s*\{[^}]*background:\s*var\(--imp-surface-2\);/s,
    );
    assert.match(bottombarCss, /#pane-rail\[hidden\]\s*\{\s*display:\s*none;\s*\}/);

    // .swarm-agents has zero outer padding/gap boxing its <imp-list> or <imp-scroll>.
    const agentsScope = /@scope\s*\(\.swarm-agents\)\s*\{\s*:scope\s*\{([^}]*)\}/.exec(agentsCss)?.[1] ?? '';
    assert.doesNotMatch(agentsScope, /\bpadding(?:-[a-z-]+)?\s*:/);
    assert.doesNotMatch(agentsScope, /\bgap\s*:/);
    assert.doesNotMatch(agentsCss, /@media\s*\(max-width:\s*47\.99rem\)\s*\{[^}]*:scope\s*\{\s*padding:/);
    assert.match(agentsCss, /\.swarm-agents-list\s*\{[^}]*padding:\s*0\s+0\s+calc\(var\(--imp-space-6\)\s*\+\s*var\(--imp-reserve-bottom,\s*0px\)\);/);
    assert.match(agentsCss, /\.swarm-agent-detail > imp-stack\s*\{[^}]*padding:\s*var\(--imp-space-3\)\s+var\(--imp-space-4\)\s+calc\(var\(--imp-space-6\)\s*\+\s*var\(--imp-reserve-bottom,\s*0px\)\);/);

    // Unpadded-parent state cards keep >= 16px inline margin on narrow screens.
    for (const [label, css] of [['feed', feedCss], ['thread', threadCss], ['agents', agentsCss]] as const) {
      assert.match(css, /:scope > imp-state-card\s*\{[^}]*max-inline-size:\s*calc\(100%\s*-\s*var\(--imp-space-8\)\);/, label);
    }

    // Settings, Tasks, Flywheel, and Quota share full-bleed scrollers, --imp-surface-2, 16px gutters, and --imp-reserve-bottom.
    const settingsHeadInner = /\.imp-wb-settings-head-inner\s*\{([^}]*)\}/.exec(settingsCss)?.[1] ?? '';
    const settingsBody = /\.imp-wb-settings-body\s*\{([^}]*)\}/.exec(settingsCss)?.[1] ?? '';
    assert.match(settingsHeadInner, /max-inline-size:\s*52rem;/);
    assert.match(settingsHeadInner, /padding:\s*var\(--imp-space-1\)\s+var\(--imp-space-4\);/);
    assert.match(settingsBody, /max-inline-size:\s*52rem;/);
    assert.match(settingsBody, /padding:\s*var\(--imp-space-0h\)\s+var\(--imp-space-4\)\s+calc\(var\(--imp-space-6\)\s*\+\s*var\(--imp-reserve-bottom,\s*0px\)\);/);

    assert.match(tasksCss, /\.imp-tasks-scroll\s*\{[^}]*scrollbar-gutter:\s*stable;[^}]*padding:\s*var\(--imp-space-3\)\s+var\(--imp-space-4\)\s+calc\(var\(--imp-space-6\)\s*\+\s*var\(--imp-reserve-bottom,\s*0px\)\);/s);
    assert.match(tasksCss, /\.imp-tasks-empty-state\s*\{[^}]*margin:\s*auto;[^}]*border:\s*var\(--imp-border-width\)\s+solid\s+var\(--imp-border-subtle\);/s);
    assert.doesNotMatch(tasksCss, /\.imp-tasks-achieved\s*\{[^}]*background:/);

    assert.match(flywheelCss, /\.fw-scroll\s*\{[^}]*scrollbar-gutter:\s*stable;[^}]*scroll-padding-block-end:[^;]*var\(--imp-reserve-bottom,\s*0px\)/s);
    assert.match(flywheelCss, /\.fw-wrap\s*\{[^}]*max-inline-size:\s*75rem;[^}]*padding:\s*var\(--imp-space-3\)\s+var\(--imp-space-4\)\s+calc\(var\(--imp-space-6\)\s*\+\s*var\(--imp-reserve-bottom,\s*0px\)\);/s);

    const quotaScope = /@scope\s*\(imp-models-quota-view\)[^{]*\{\s*:scope\s*\{([^}]*)\}/.exec(quotaCss)?.[1] ?? '';
    assert.match(quotaScope, /max-inline-size:\s*100%;/);
    assert.match(quotaScope, /background-color:\s*var\(--imp-surface-2\);/);
    assert.match(quotaScope, /var\(--imp-reserve-bottom,\s*0px\)/);
    assert.doesNotMatch(quotaScope, /--imp-inset-bottom/);
    assert.match(quotaCss, /:scope:not\(imp-shell \*\)\s*\{[^}]*--imp-inset-bottom/);
    assert.match(quotaCss, /:scope > :not\(imp-models-quota-drawer\)\s*\{[^}]*max-inline-size:\s*calc\(75rem\s*-\s*var\(--imp-space-8\)\);/);
  });

  it('12c. floats the desktop (>768px) omnibox with pointer-events pass-through, token elevation & additive reserve-bottom clearance (task-323)', () => {
    const readCss = (rel: string): string =>
      readFileSync(resolve(REPO_ROOT, rel), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');
    const bottombarCss = readCss('packages/workbench/ui/bottombar.css');
    const shellCss = readCss('packages/workbench/ui/shell.css');
    const feedCss = readCss('clients/web/components/feed.css');
    const feedTs = readFileSync(resolve(REPO_ROOT, 'clients/web/components/feed.ts'), 'utf8');
    const compShellCss = readCss('clients/web/components/shell.css');
    const activityCss = readCss('packages/swarm/ui/activity_preview.css');

    // Base (<= 768px) bottombar stays docked on --imp-surface-1 with hairline top border.
    assert.match(bottombarCss, /#pane-bottombar\s*\{\s*background:\s*var\(--imp-surface-1\);\s*border-block-start:\s*var\(--imp-border-width\)\s+solid\s+var\(--imp-border-subtle\);/);

    // Extract the exact @media (width > 768px) desktop floating block.
    const marker = '@media (width > 768px)';
    const start = bottombarCss.indexOf(marker);
    assert.ok(start >= 0, 'bottombar.css must declare @media (width > 768px) floating rules');
    const open = bottombarCss.indexOf('{', start);
    let depth = 0;
    let end = open;
    for (; end < bottombarCss.length; end++) {
      if (bottombarCss[end] === '{') depth++;
      else if (bottombarCss[end] === '}' && --depth === 0) break;
    }
    const floatBlock = bottombarCss.slice(open + 1, end);

    // Rail spans full height (rows 1 / 4) across all >=600px tiers with topbar & bottombar docked beside it;
    // generic <imp-shell> slot defaults stay untouched; bottombar overlays row 2 end transparently at >768px.
    assert.match(bottombarCss, /#pane-rail\s*\{[^}]*grid-row:\s*1\s*\/\s*4;[^}]*padding-block:\s*var\(--imp-inset-top\)\s+var\(--imp-inset-bottom\);/s);
    assert.match(
      bottombarCss,
      /#shell\[data-widget='workbench\.shell'\]\[data-has-rail-start\]\s*>\s*:is\(#pane-topbar,\s*#pane-bottombar\)\s*\{\s*grid-column:\s*2\s*\/\s*-1;\s*padding-inline-start:\s*0;\s*\}/,
    );
    assert.doesNotMatch(floatBlock, /> #pane-rail\s*\{[^}]*grid-row\s*:/s);
    assert.match(compShellCss, /:scope > \[data-slot='topbar'\]\s*\{[^}]*grid-column:\s*1\s*\/\s*-1;/s);
    assert.match(compShellCss, /:scope > \[data-slot='rail'\]\s*\{[^}]*grid-row:\s*2;/s);
    assert.match(floatBlock, /:not\(\[data-omnibox-docked\]\) > #pane-bottombar\s*\{[^}]*grid-row:\s*2;[^}]*align-self:\s*end;[^}]*z-index:\s*var\(--imp-z-float\);[^}]*background:\s*transparent;[^}]*border-block-start:\s*0;[^}]*pointer-events:\s*none;/s);
    assert.match(floatBlock, /&::after\s*\{\s*display:\s*none;\s*\}/);
    assert.match(floatBlock, /> \.imp-wb-bottombar\s*\{[^}]*padding-block:\s*var\(--imp-space-1\)\s+var\(--imp-space-3\);/s);

    // Only the capsule, opaque meta strip, and open popovers capture pointer events (active-filters lives in #pane-topbar).
    assert.match(floatBlock, /\.imp-wb-omnibox > imp-omnibox\s*\{\s*pointer-events:\s*auto;/);
    assert.doesNotMatch(floatBlock, /active-filter/, 'dead floating-bottombar active-filter rules must be removed');
    assert.match(floatBlock, /\.imp-wb-omnibox-meta:not\(\[hidden\]\)\s*\{[^}]*inline-size:\s*fit-content;[^}]*background-color:\s*var\(--imp-surface-overlay\);[^}]*box-shadow:\s*var\(--imp-shadow-2\);[^}]*pointer-events:\s*auto;/s);
    assert.match(floatBlock, /\[popover\]:not\(\[data-state='closed'\]\):not\(\[data-state='exiting'\]\)\s*\{\s*pointer-events:\s*auto;\s*\}/);
    const barRule = /\[data-part='bar'\]\s*\{([^}]*)\}/.exec(floatBlock)?.[1] ?? '';
    assert.match(barRule, /background-color:\s*var\(--imp-surface-overlay\);/);
    assert.match(barRule, /box-shadow:\s*var\(--imp-shadow-2\);/);
    assert.doesNotMatch(barRule, /border-color\s*:/, 'must preserve :focus-within and command-mode accent border-color');

    // S6: explicit omnibox destination formatting & single canonical target-pill contract.
    assert.equal(wb.formatOmniboxDestination({ kind: 'omni' }, 'main'), 'Message #main');
    assert.equal(wb.formatOmniboxDestination({ kind: 'omni' }, 'ops', '', '@lead '), 'Message @lead in #ops');
    assert.equal(wb.formatOmniboxDestination({ kind: 'thread', threadId: 'post-42', shortId: 'post-42' }, 'main'), 'Reply to thread #post-42');
    const taskT = { kind: 'task' as const, taskId: 'task-9', shortId: 'task-9', threadId: 'post-9' };
    assert.equal(wb.formatOmniboxDestination(taskT, 'main'), 'Reply to task-9 \u00b7 thread');
    assert.equal(wb.formatOmniboxDestination(taskT, 'main', 'task-9 \u00b7 #ui thread'), 'Reply to task-9 \u00b7 #ui thread');
    assert.deepEqual(
      wb.resolveOmniboxTargetPill(taskT, 'main', 'Reply to task-9 \u00b7 #ui thread', false),
      { id: 'task:task-9', label: 'Reply to task-9 \u00b7 #ui thread', clearable: true },
    );
    assert.equal(wb.resolveOmniboxTargetPill({ kind: 'omni' }, 'main', 'Message #main', false), null);
    assert.deepEqual(
      wb.resolveOmniboxTargetPill({ kind: 'omni' }, 'main', 'Message #main', true),
      { id: 'dest:main', label: 'Message #main', clearable: false },
    );

    // Logical CSS only and zero undefined --imp-* tokens in the floating block.
    assert.doesNotMatch(floatBlock, /(?:^|[;{\s])(?:margin|padding|border|inset)-(?:top|right|bottom|left)\s*:|(?:^|[;{\s])(?:top|right|bottom|left|width|height|min-width|max-width|min-height|max-height)\s*:/m);
    const tokens = new Set<string>();
    for (const f of ['tokens.css', 'scales.css', 'base.css']) {
      for (const m of readFileSync(resolve(REPO_ROOT, 'clients/web/theme', f), 'utf8').matchAll(/(--imp-[a-z0-9-]+)\s*:/g)) tokens.add(m[1]!);
    }
    for (const m of floatBlock.matchAll(/var\(\s*(--imp-[a-z0-9-]+)/g)) {
      assert.ok(tokens.has(m[1]!), `bottombar.css floating block uses undefined token ${m[1]}`);
    }

    // Additive bottom clearance for feeds/approvals/thread activity bar (legacy solo-stream removed), drawer reserve isolation, and border-box log RO.
    assert.match(feedCss, /\.imp-feed-log\s*\{[^}]*padding-block-end:\s*calc\(var\(--imp-space-2\)\s*\+\s*var\(--imp-reserve-bottom,\s*0px\)\);/s);
    assert.doesNotMatch(shellCss, /\.imp-wb-solo-stream\b/);
    assert.match(shellCss, /\.imp-wb-approval\s*\{[^}]*inset-block-end:\s*calc\(var\(--imp-space-3\)\s*\+\s*var\(--imp-reserve-bottom,\s*0px\)\);/s);
    assert.match(feedTs, /this\._ro\s*=\s*ro;\s*ro\.observe\(this\._scroller!\);\s*ro\.observe\(this\._log!,\s*\{\s*box:\s*'border-box'\s*\}\)/);
    assert.match(compShellCss, /:scope > \[data-slot='drawer'\]\s*\{[^}]*--imp-reserve-bottom:\s*var\(--_shell-drawer-reserve-bottom,\s*0px\);/s);
    assert.match(activityCss, /imp-feed:has\(~\s*\.swarm-thread-activity:not\(\[hidden\]\)\)\s*\{\s*--imp-reserve-bottom:\s*0px;\s*\}/);
    assert.match(activityCss, /padding:\s*var\(--imp-space-1\)\s+var\(--imp-space-3\)\s+calc\(var\(--imp-space-1\)\s*\+\s*var\(--imp-reserve-bottom,\s*0px\)\);/);
  });

  it('13. builds accessible clickable breadcrumbs for all detail & list routes with stale-override rejection (task-6326)', async () => {
    const popped: wb.WorkbenchViewId[] = [];
    const patched: Array<Partial<wb.WorkbenchParams>> = [];
    const actions = {
      onPopDetail: (v: wb.WorkbenchViewId) => { popped.push(v); },
      onPatchParams: (p: Partial<wb.WorkbenchParams>) => { patched.push(p); },
    };
    const mk = (patch: Partial<wb.WorkbenchParams>): wb.WorkbenchParams =>
      Object.freeze({ view: 'chat', ...patch } as wb.WorkbenchParams);
    const crumbsFor = (
      p: wb.WorkbenchParams,
      overrides: Readonly<Partial<Record<string, wb.WorkbenchDetailBreadcrumbEventDetail>>> = {},
      snap: wb.SettingsSnapshot | null = null,
    ) => wb.buildWorkbenchBreadcrumbs(p, overrides, snap, actions, undefined, TEST_PAGES);

    // List views emit single-segment captions with zero parent button.
    for (const [view, label] of [['chat', 'Chat'], ['tasks', 'Tasks'], ['quota', 'Quota'], ['agents', 'Agents'], ['settings', 'Settings']] as const) {
      const crumbs = crumbsFor(mk({ view }));
      assert.equal(crumbs.length, 1);
      assert.equal(crumbs[0]!.label, label);
      assert.equal(crumbs[0]!.onActivate, undefined);
    }

    // Agent detail: normalizes @/agent: prefix, accepts matching override, rejects stale override.
    const agentCrumbs = crumbsFor(mk({ view: 'agents', agent: 'agent:lead' }));
    assert.deepEqual(agentCrumbs.map((c) => c.label), ['Agents', '@lead']);
    agentCrumbs[0]!.onActivate?.();
    assert.deepEqual(popped, ['agents']);

    const staleAgent = crumbsFor(
      mk({ view: 'agents', agent: 'worker2' }),
      { agents: { view: 'agents', keys: ['lead'], segments: [{ label: '@lead' }] } },
    );
    assert.deepEqual(staleAgent.map((c) => c.label), ['Agents', '@worker2']);

    // Human profile: plugin supplies rootLabel='Profile' via detail breadcrumb override; rejects colliding agent override, accepts human: alias override, suppresses agent prefill.
    const humanCrumbs = crumbsFor(
      mk({ view: 'agents', human: 'human:alice' }),
      { agents: { view: 'agents', keys: ['alice', '@alice'], segments: [{ label: '@stale-agent' }] } },
    );
    assert.deepEqual(humanCrumbs.map((c) => c.label), ['Profile', '@alice']);
    humanCrumbs[0]!.onActivate?.();
    assert.deepEqual(popped, ['agents', 'agents']);
    const humanAlias = crumbsFor(
      mk({ view: 'agents', human: 'owner' }),
      { agents: { view: 'agents', keys: ['human:alex', 'human:owner'], rootLabel: 'Profile', segments: [{ label: '@alex' }] } },
    );
    assert.deepEqual(humanAlias.map((c) => c.label), ['Profile', '@alex']);
    const omni = await import('../omnibox.ts');
    assert.equal(omni.resolveAgentMentionPrefill('human:alice'), '');
    assert.equal(omni.resolveAgentMentionPrefill('lead'), '@lead ');

    // Quota detail: resolves human displayName + 3-segment Pool -> Model breadcrumb with middle patch action.
    const quotaCrumbs = crumbsFor(
      mk({ view: 'quota', focus: 'anthropic:api:sonnet-tier4', model: 'claude-sonnet-4-6' }),
      {
        quota: {
          view: 'quota',
          keys: ['anthropic:api:sonnet-tier4'],
          model: 'claude-sonnet-4-6',
          segments: [
            { label: 'Anthropic Sonnet Guarded', patch: { focus: 'anthropic:api:sonnet-tier4', model: '' } },
            { label: 'Claude Sonnet 4.6' },
          ],
        },
      },
    );
    assert.deepEqual(quotaCrumbs.map((c) => c.label), ['Quota', 'Anthropic Sonnet Guarded', 'Claude Sonnet 4.6']);
    quotaCrumbs[1]!.onActivate?.();
    assert.deepEqual(patched, [{ focus: 'anthropic:api:sonnet-tier4', model: '' }]);

    // Chat thread: defaults to 'Thread' (never raw internal ID) and honors resolved subject + reply meta.
    const fallbackThread = crumbsFor(mk({ view: 'chat', thread: 'node-1797723096653-abc' }));
    assert.deepEqual(fallbackThread.map((c) => c.label), ['Chat', 'Thread']);
    const titledThread = crumbsFor(
      mk({ view: 'chat', thread: 'node-1797723096653-abc' }),
      { chat: { view: 'chat', keys: ['node-1797723096653-abc'], segments: [{ label: 'Release checklist', meta: '2 replies' }] } },
    );
    assert.deepEqual(titledThread.map((c) => c.label), ['Chat', 'Release checklist']);
    assert.equal(titledThread[1]!.meta, '2 replies');

    // Settings section: resolves human section title from snapshot, falling back to title-case.
    const snap = {
      file: { path: 'config.toml', exists: true, mtimeMs: 0, overrideCount: 0 },
      sections: [
        { id: 'models', title: 'Models & Providers', category: 'core', description: '', fields: [] },
      ],
      pendingRestartKeys: [],
      allowRestart: false,
    } as unknown as wb.SettingsSnapshot;
    const secCrumbs = crumbsFor(mk({ view: 'settings', section: 'models' }), {}, snap);
    assert.deepEqual(secCrumbs.map((c) => c.label), ['Settings', 'Models & Providers']);
    secCrumbs[0]!.onActivate?.();
    assert.deepEqual(popped, ['agents', 'agents', 'settings']);

    // Multi-channel Chat breadcrumbs: `Chat > main`, `Chat > imp::flywheel`, and
    // `Chat > imp::flywheel > <thread>` (middle segment returns to `imp::flywheel`, root to `main`).
    patched.length = 0;
    const mainChCrumbs = crumbsFor(
      mk({ view: 'chat', channel: '' }),
      { chat: { view: 'chat', keys: ['channel:main'], segments: [{ label: 'main' }] } },
    );
    assert.deepEqual(mainChCrumbs.map((c) => c.label), ['Chat', 'main']);
    const badgedChCrumbs = crumbsFor(
      mk({ view: 'chat', channel: '' }),
      { chat: { view: 'chat', keys: ['channel:main'], segments: [{ label: 'main', badge: 4.7 }] } },
    );
    assert.equal(badgedChCrumbs[1]!.badge, 4);
    const zeroBadged = crumbsFor(
      mk({ view: 'chat', channel: '' }),
      { chat: { view: 'chat', keys: ['channel:main'], segments: [{ label: 'main', badge: 0 }] } },
    );
    assert.equal(zeroBadged[1]!.badge, undefined);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeCount: 3.9 })?.badgeCount, 3);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeCount: 0 })?.badgeCount, undefined);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeCount: 3, mentionBadgeCount: 9 })?.mentionBadgeCount, 3);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeCount: 3, mentionBadgeCount: 1.8 })?.mentionBadgeCount, 1);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeCount: 0, mentionBadgeCount: 2 })?.mentionBadgeCount, undefined);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, indicatorCount: 4, indicatorMentions: 7 })?.indicatorMentions, 4);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, indicatorCount: 0, indicatorMentions: 2 })?.indicatorMentions, undefined);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, indicatorCount: 4, indicatorMentions: -1 })?.indicatorMentions, undefined);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, pressed: true })?.pressed, true);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, pressed: false })?.pressed, false);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, pressed: 'true' })?.pressed, undefined);

    const leafToggle = wb.parseWorkbenchViewAction({
      onActivate: () => {},
      pressed: false,
      ariaLabel: 'main, filter unread',
      title: 'main · Filter unread',
      focusKey: 'swarm-channel-unread',
    })!;
    const actionLeafCrumbs = crumbsFor(
      mk({ view: 'chat', channel: '' }),
      { chat: { view: 'chat', keys: ['channel:main'], segments: [{ label: 'main', action: leafToggle }] } },
    );
    assert.equal(actionLeafCrumbs[1]!.action, leafToggle, 'leaf segment forwards validated action');
    const midActionCrumbs = crumbsFor(
      mk({ view: 'chat', channel: '', thread: 't1' }),
      {
        chat: {
          view: 'chat',
          keys: ['t1'],
          segments: [{ label: 'main', patch: { channel: '', thread: '' }, action: leafToggle }, { label: 'Thread 1' }],
        },
      },
    );
    assert.equal(midActionCrumbs[1]!.action, undefined, 'non-leaf ancestor ignores leaf action');
    assert.equal(typeof midActionCrumbs[1]!.onActivate, 'function', 'non-leaf ancestor keeps patch navigation');
    assert.equal(midActionCrumbs[2]!.action, undefined, 'plain thread leaf stays non-interactive');

    // Generic breadcrumb badgeAction / mentionBadgeAction validation & leaf-only forwarding (task-305).
    const onBadge = (): void => {};
    const onMention = (): void => {};
    const cyclicBadge: Record<string, unknown> = {
      onActivate: onBadge,
      pressed: true,
      ariaLabel: '  3 unread, filter unread ',
      title: ' main · Unread filter on ',
      focusKey: ' badge-u ',
      filterKey: ' unread ',
    };
    cyclicBadge['badgeAction'] = cyclicBadge;
    const withBadges = wb.parseWorkbenchViewAction({
      onActivate: () => {},
      badgeCount: 5,
      mentionBadgeCount: 2,
      badgeAction: cyclicBadge,
      mentionBadgeAction: { onActivate: onMention, pressed: false, ariaLabel: '2 unread mentions, filter mentions', focusKey: 'badge-m' },
    })!;
    assert.deepEqual(withBadges.badgeAction, {
      onActivate: onBadge,
      pressed: true,
      ariaLabel: '3 unread, filter unread',
      title: 'main · Unread filter on',
      focusKey: 'badge-u',
      filterKey: 'unread',
    });
    assert.equal('badgeAction' in (withBadges.badgeAction as unknown as Record<string, unknown>), false, 'badgeAction is non-recursive');
    assert.equal(withBadges.mentionBadgeAction?.onActivate, onMention);
    assert.equal(withBadges.mentionBadgeAction?.pressed, false);
    const badBadges = wb.parseWorkbenchViewAction({
      onActivate: () => {},
      badgeAction: { onActivate: 'nope', pressed: true },
      mentionBadgeAction: { onActivate: onMention, pressed: 'yes', ariaLabel: '   ', title: 7, filterKey: '  ' },
    })!;
    assert.equal(badBadges.badgeAction, undefined, 'invalid badgeAction fails closed');
    assert.deepEqual(badBadges.mentionBadgeAction, { onActivate: onMention });
    const segBadgeCrumbs = crumbsFor(
      mk({ view: 'chat', channel: '', thread: 't1' }),
      {
        chat: {
          view: 'chat',
          keys: ['t1'],
          segments: [
            { label: 'main', patch: { channel: '', thread: '' }, badgeAction: withBadges.badgeAction, mentionBadgeAction: withBadges.mentionBadgeAction },
            { label: 'Thread 1', mentionBadge: 1, mentionBadgeAction: withBadges.mentionBadgeAction },
          ],
        },
      },
    );
    assert.equal(segBadgeCrumbs[1]!.badgeAction, undefined, 'non-leaf ancestor drops badgeAction');
    assert.equal(segBadgeCrumbs[1]!.mentionBadgeAction, undefined, 'non-leaf ancestor drops mentionBadgeAction');
    assert.equal(segBadgeCrumbs[2]!.mentionBadgeAction, withBadges.mentionBadgeAction, 'leaf forwards mentionBadgeAction');

    // Orthogonal waitingBadgeCount / waitingBadge / waitingBadgeAction (never clamped to badge, task-400).
    const onWaiting = (): void => {};
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeCount: 0, waitingBadgeCount: 4.9 })?.waitingBadgeCount, 4);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeCount: 1, waitingBadgeCount: 7 })?.waitingBadgeCount, 7);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, waitingBadgeCount: 2 })?.waitingBadgeCount, 2);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, waitingBadgeCount: 0 })?.waitingBadgeCount, undefined);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, waitingBadgeCount: Number.NaN })?.waitingBadgeCount, undefined);
    const withWait = wb.parseWorkbenchViewAction({
      onActivate: () => {},
      waitingBadgeCount: 3,
      waitingBadgeAction: { onActivate: onWaiting, pressed: true, ariaLabel: ' 3 waiting on you, filter waiting on you ', focusKey: 'badge-w' },
    })!;
    assert.deepEqual(withWait.waitingBadgeAction, {
      onActivate: onWaiting,
      pressed: true,
      ariaLabel: '3 waiting on you, filter waiting on you',
      focusKey: 'badge-w',
    });
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, waitingBadgeAction: { onActivate: 42 } })?.waitingBadgeAction, undefined);
    const waitSegCrumbs = crumbsFor(
      mk({ view: 'chat', channel: '', thread: 't1' }),
      {
        chat: {
          view: 'chat',
          keys: ['t1'],
          segments: [
            { label: 'main', patch: { channel: '', thread: '' }, waitingBadge: 3, waitingBadgeAction: withWait.waitingBadgeAction },
            { label: 'Thread 1', badge: 1, waitingBadge: 5.7, waitingBadgeAction: withWait.waitingBadgeAction },
          ],
        },
      },
    );
    assert.equal(waitSegCrumbs[1]!.waitingBadgeAction, undefined, 'non-leaf ancestor drops waitingBadgeAction');
    assert.equal(waitSegCrumbs[2]!.waitingBadge, 5, 'waitingBadge is never clamped to badge');
    assert.equal(waitSegCrumbs[2]!.waitingBadgeAction, withWait.waitingBadgeAction, 'leaf forwards waitingBadgeAction');

    // Optional generic badgeIcon trims strings, drops blank/non-string values, and stays opt-in (task-fw-c1689fcbe69ab2ea).
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeCount: 2, badgeIcon: ' mail ' })?.badgeIcon, 'mail');
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeIcon: '   ' })?.badgeIcon, undefined);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeIcon: 123 })?.badgeIcon, undefined);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: () => {}, badgeCount: 2 })?.badgeIcon, undefined);
    const iconSegCrumbs = crumbsFor(
      mk({ view: 'chat', channel: '', thread: 't1' }),
      {
        chat: {
          view: 'chat',
          keys: ['t1'],
          segments: [
            { label: 'main', patch: { channel: '', thread: '' }, badge: 2, badgeIcon: '   ' },
            { label: 'Thread 1', badge: 3, badgeIcon: ' mail ' },
          ],
        },
      },
    );
    assert.equal(iconSegCrumbs[1]!.badgeIcon, undefined, 'blank badgeIcon omitted');
    assert.equal(iconSegCrumbs[2]!.badgeIcon, 'mail', 'segment badgeIcon trimmed and forwarded');

    const pluginChCrumbs = crumbsFor(
      mk({ view: 'chat', channel: 'imp::flywheel' }),
      { chat: { view: 'chat', keys: ['channel:imp::flywheel'], segments: [{ label: 'imp::flywheel' }] } },
    );
    assert.deepEqual(pluginChCrumbs.map((c) => c.label), ['Chat', 'imp::flywheel']);
    pluginChCrumbs[0]!.onActivate?.();
    assert.deepEqual(patched, [{ channel: '', thread: '' }]);

    // Fallback channel breadcrumb avoids flashing bare `Chat` while an override is still stale/pending.
    const pendingChCrumbs = crumbsFor(
      mk({ view: 'chat', channel: 'design' }),
      { chat: { view: 'chat', keys: ['channel:main'], segments: [{ label: 'main' }] } },
    );
    assert.deepEqual(pendingChCrumbs.map((c) => c.label), ['Chat', 'design']);

    const pluginThreadCrumbs = crumbsFor(
      mk({ view: 'chat', channel: 'imp::flywheel', thread: 'msg-fw-1' }),
      {
        chat: {
          view: 'chat',
          keys: ['msg-fw-1'],
          segments: [
            { label: 'imp::flywheel', patch: { channel: 'imp::flywheel', thread: '' } },
            { label: 'task-42: Ship channel list', meta: '3 replies' },
          ],
        },
      },
    );
    assert.deepEqual(pluginThreadCrumbs.map((c) => c.label), ['Chat', 'imp::flywheel', 'task-42: Ship channel list']);
    assert.equal(pluginThreadCrumbs[2]!.meta, '3 replies');
    pluginThreadCrumbs[1]!.onActivate?.();
    pluginThreadCrumbs[0]!.onActivate?.();
    assert.deepEqual(patched, [
      { channel: '', thread: '' },
      { channel: 'imp::flywheel', thread: '' },
      { channel: '', thread: '' },
    ]);

    // Fallback thread breadcrumb preserves `imp::flywheel` without splitting on `::`.
    const fallbackPluginThread = crumbsFor(mk({ view: 'chat', channel: 'imp::flywheel', thread: 'msg-fw-2' }));
    assert.deepEqual(fallbackPluginThread.map((c) => c.label), ['Chat', 'imp::flywheel', 'Thread']);

    // URL parse/serialize round-trips `imp::flywheel` (both literal and percent-encoded) and omits `main`.
    const parsedRaw = wb.parseWorkbenchParams(new URLSearchParams('view=chat&channel=imp::flywheel'), TEST_PAGES);
    assert.equal(parsedRaw.channel, 'imp::flywheel');
    const parsedEnc = wb.parseWorkbenchParams(new URLSearchParams('view=chat&channel=imp%3A%3Aflywheel'), TEST_PAGES);
    assert.equal(parsedEnc.channel, 'imp::flywheel');
    const parsedMain = wb.parseWorkbenchParams(new URLSearchParams('view=chat&channel=MAIN'), TEST_PAGES);
    assert.equal(parsedMain.channel, '');
    const ser = wb.serializeWorkbenchParams(new URLSearchParams(), parsedRaw, TEST_PAGES);
    assert.equal(ser.get('channel'), 'imp::flywheel');
    const serMain = wb.serializeWorkbenchParams(new URLSearchParams('channel=imp::flywheel'), parsedMain, TEST_PAGES);
    assert.equal(serMain.has('channel'), false);
  });

  it('13b. validates generic root view actions, binds only the matching view breadcrumb, and stays decoupled from swarm (task-11)', () => {
    assert.equal(wb.WORKBENCH_VIEW_ACTION_EVENT, 'imp-workbench-view-action');
    assert.equal(wb.parseWorkbenchViewAction(null), null);
    assert.equal(wb.parseWorkbenchViewAction({}), null);
    assert.equal(wb.parseWorkbenchViewAction({ onActivate: 'nope' }), null);

    let activations = 0;
    const onActivate = (): void => { activations += 1; };
    const onTriggerChange = (): void => {};
    const parsed = wb.parseWorkbenchViewAction({
      onActivate,
      hasPopup: 'dialog',
      expanded: false,
      controls: '  drawer-1  ',
      ariaLabel: '  Chat, open channels ',
      title: ' Channels ',
      indicator: true,
      indicatorCount: 3.9,
      focusKey: '  ch-trigger ',
      onTriggerChange,
    });
    assert.ok(parsed);
    assert.equal(parsed.hasPopup, 'dialog');
    assert.equal(parsed.expanded, false);
    assert.equal(parsed.controls, 'drawer-1');
    assert.equal(parsed.ariaLabel, 'Chat, open channels');
    assert.equal(parsed.title, 'Channels');
    assert.equal(parsed.indicator, true);
    assert.equal(parsed.indicatorCount, 3);
    assert.equal(parsed.focusKey, 'ch-trigger');
    assert.equal(parsed.onTriggerChange, onTriggerChange);

    // Invalid optional fields fail closed (omitted rather than coerced).
    const sanitized = wb.parseWorkbenchViewAction({
      onActivate,
      hasPopup: 'grid',
      expanded: 'true',
      controls: '   ',
      indicator: 1,
      indicatorCount: -4,
      onTriggerChange: 42,
    });
    assert.ok(sanitized);
    assert.equal(sanitized.hasPopup, undefined);
    assert.equal(sanitized.expanded, undefined);
    assert.equal(sanitized.controls, undefined);
    assert.equal(sanitized.indicator, undefined);
    assert.equal(sanitized.indicatorCount, undefined);
    assert.equal(sanitized.onTriggerChange, undefined);

    const popped: string[] = [];
    const patched: Array<Record<string, unknown>> = [];
    const actions = {
      onPopDetail: (v: string) => popped.push(v),
      onPatchParams: (p: Record<string, unknown>) => patched.push(p),
    };
    const mk = (over: Record<string, unknown>) => ({ ...wb.DEFAULT_WORKBENCH_PARAMS, ...over });
    const viewActions = { chat: parsed };

    // Root Chat receives `action` across list, channel, and thread routes (without popping/resetting on click);
    // middle channel breadcrumb still closes the open thread back to that channel.
    const soloChat = wb.buildWorkbenchBreadcrumbs(mk({ view: 'chat' }), {}, null, actions, viewActions, TEST_PAGES);
    assert.equal(soloChat.length, 1);
    assert.equal(soloChat[0]!.action, parsed);
    assert.equal(soloChat[0]!.onActivate, undefined);

    const threadChat = wb.buildWorkbenchBreadcrumbs(
      mk({ view: 'chat', channel: 'imp::alpha', thread: 't-1' }),
      {
        chat: {
          view: 'chat',
          keys: ['t-1'],
          segments: [
            { label: 'Alpha', patch: { channel: 'imp::alpha', thread: '' } },
            { label: 'Thread 1' },
          ],
        },
      },
      null,
      actions,
      viewActions,
      TEST_PAGES,
    );
    assert.deepEqual(threadChat.map((c) => c.label), ['Chat', 'Alpha', 'Thread 1']);
    assert.equal(threadChat[0]!.action, parsed);
    assert.equal(threadChat[0]!.onActivate, undefined);
    threadChat[0]!.action!.onActivate({} as HTMLButtonElement);
    assert.equal(activations, 1);
    threadChat[1]!.onActivate?.();
    assert.deepEqual(patched, [{ channel: 'imp::alpha', thread: '' }]);
    assert.deepEqual(popped, []);

    // Non-Chat views never inherit Chat's root action; solo Workbench (no viewActions) keeps plain Chat.
    for (const view of ['agents', 'quota', 'settings'] as const) {
      const crumbs = wb.buildWorkbenchBreadcrumbs(mk({ view }), {}, null, actions, viewActions, TEST_PAGES);
      assert.equal(crumbs[0]!.action, undefined, `${view} must not inherit chat view action`);
      assert.equal(crumbs[0]!.onActivate, undefined);
    }
    const plainChat = wb.buildWorkbenchBreadcrumbs(mk({ view: 'chat' }), {}, null, actions, {}, TEST_PAGES);
    assert.equal(plainChat[0]!.action, undefined);
    assert.equal(plainChat[0]!.onActivate, undefined);

    // Plugin isolation: workbench topbar/shell/index never import packages/swarm/ui.
    for (const f of ['topbar.ts', 'shell.ts', 'index.ts']) {
      const src = readFileSync(resolve(WB_UI, f), 'utf8');
      assert.doesNotMatch(src, /from\s+['"][^'"]*swarm/i, `${f} must not import packages/swarm`);
    }
  });

  it('13c. matches multi-segment breadcrumb leaf/text inline inset to clickable link padding (task-15)', () => {
    const topbarCss = readFileSync(resolve(WB_UI, 'topbar.css'), 'utf8');
    assert.match(
      topbarCss,
      /\.imp-wb-breadcrumb-link\s*\{[^}]*padding-inline:\s*var\(--imp-space-2\);/,
      'clickable breadcrumb link defines --imp-space-2 inline padding',
    );
    assert.match(
      topbarCss,
      /\.imp-wb-topbar-title:not\(\[data-depth='1'\]\)\s+\.imp-wb-breadcrumb-current\s*\{[^}]*padding-inline-start:\s*var\(--imp-space-2\);/,
      'multi-segment breadcrumb leaf must match link start inset so labels do not shift when opening/closing a thread',
    );
    assert.match(
      topbarCss,
      /\.imp-wb-topbar-title:not\(\[data-depth='1'\]\)\s+\.imp-wb-breadcrumb-text\s*\{[^}]*padding-inline:\s*var\(--imp-space-2\);/,
      'non-interactive multi-segment breadcrumb text must match link inline padding',
    );
    // Single-segment root titles (data-depth='1') keep zero inline padding to stay flush with --imp-space-4.
    const baseCurrentRule = /\.imp-wb-breadcrumb-current,\s*\.imp-wb-breadcrumb-text\s*\{([^}]*)\}/.exec(topbarCss);
    assert.ok(baseCurrentRule, 'base .imp-wb-breadcrumb-current rule exists');
    assert.doesNotMatch(baseCurrentRule[1]!, /padding-inline/, 'depth=1 breadcrumb current/text must not gain extra inline padding');
  });

  it('14. parses, merges, filters, and orders plugin attachment sources and restores attachment-only drafts', () => {
    assert.equal(wb.parseAttachmentSourceDescriptor(null), null);
    assert.equal(wb.parseAttachmentSourceDescriptor({ plugin: 'alpha', id: 'a' }), null);
    assert.equal(
      wb.parseAttachmentSourceDescriptor({ plugin: 'alpha', id: 'a', label: 'A', browse: false, upload: false }),
      null,
    );

    const parsed = wb.parseAttachmentSourceDescriptor({
      plugin: 'alpha',
      id: 'docs',
      label: 'Docs',
      description: '  Workspace docs  ',
      icon: 'file',
      group: 'alpha_grp',
      browse: true,
      upload: true,
      maxBytes: 2048.9,
      order: 10,
    });
    assert.ok(parsed);
    assert.equal(parsed.key, 'alpha:docs');
    assert.equal(parsed.description, 'Workspace docs');
    assert.equal(parsed.maxBytes, 2048);
    assert.equal(parsed.upload, true);

    const beta = wb.parseAttachmentSourceDescriptor({
      plugin: 'beta',
      id: 'clips',
      label: 'Clips',
      icon: 'code',
      order: 20,
    })!;
    const overrideAlpha = {
      key: 'alpha:docs',
      plugin: 'alpha',
      id: 'docs',
      label: 'Docs (Custom)',
      icon: 'folder',
      group: 'alpha_grp',
      browse: true,
      upload: false,
      order: 10,
    };
    const tie = {
      key: 'aardvark:notes',
      plugin: 'aardvark',
      id: 'notes',
      label: 'Clips',
      order: 20,
    };

    const merged = wb.mergeAttachmentSources([beta, parsed], [overrideAlpha, tie], []);
    assert.deepEqual(merged.map((s) => s.key), ['alpha:docs', 'aardvark:notes', 'beta:clips']);
    assert.equal(merged[0]!.label, 'Docs (Custom)');

    // Disabled plugin and disabled group both filter immediately without affecting other sources.
    assert.deepEqual(
      wb.mergeAttachmentSources([beta, parsed], [tie], ['alpha']).map((s) => s.key),
      ['aardvark:notes', 'beta:clips'],
    );
    assert.deepEqual(
      wb.mergeAttachmentSources([beta, parsed], [], ['alpha_grp']).map((s) => s.key),
      ['beta:clips'],
    );

    assert.equal(wb.formatAttachmentSize(0), '0 B');
    assert.equal(wb.formatAttachmentSize(512), '512 B');
    assert.equal(wb.formatAttachmentSize(1536), '1.5 KiB');
    assert.equal(wb.formatAttachmentSize(20 * 1024), '20 KiB');
    assert.equal(wb.formatAttachmentSize(2 * 1024 * 1024), '2.0 MiB');

    const err = new wb.AttachmentSourceError('Blocked secret', {
      code: 'forbidden',
      reason: 'sensitive_file',
      status: 403,
    });
    assert.equal(err.code, 'forbidden');
    assert.equal(err.reason, 'sensitive_file');
    assert.equal(err.status, 403);

    // Attachment-only failed send restores chips without adding stray newlines and dedupes blobId.
    const a1 = { blobId: 'b1', name: 'README.md', mime: 'text/markdown', size: 12 };
    const a2 = { blobId: 'b2', name: 'notes.txt', mime: 'text/plain', size: 5 };
    const restored = wb.mergeRestoredDraft(
      { text: '', attachments: [a1], selectionStart: 0, selectionEnd: 0, updatedMs: 1 },
      '',
      [a1, a2],
      2,
    );
    assert.equal(restored.text, '');
    assert.deepEqual(restored.attachments.map((a) => a.blobId), ['b1', 'b2']);
  });

  it('validates recent attachments, secret filtering, preview MIME/icons, mobile capture, and bounded concurrency', async () => {
    const idA = 'a'.repeat(64);
    const idB = 'b'.repeat(64);
    const idC = 'c'.repeat(64);

    assert.equal(wb.MAX_ATTACHMENT_BYTES, 8 * 1024 * 1024);
    assert.equal(wb.MAX_SOURCE_ATTACHMENT_BYTES, 2 * 1024 * 1024);
    assert.equal(wb.MAX_DRAFT_ATTACHMENTS, 16);
    assert.equal(wb.MAX_CONCURRENT_ATTACHMENT_UPLOADS, 3);
    assert.equal(wb.RECENT_ATTACHMENTS_SNAP_KEY, 'snap:recent_attachments');
    assert.equal(wb.RECENT_PREVIEW_THUMB_WIDTH, 320);
    assert.equal(wb.MAX_WARM_RECENT_PREVIEWS, 12);
    assert.equal(wb.MAX_UNCACHED_VIDEO_PREVIEW_BYTES, 512 * 1024);

    // parseRecentAttachment validates canonical raster width/height/thumb_url and rejects spoofed/SVG URLs.
    const parsedThumb = wb.parseRecentAttachment({
      id: idA,
      filename: 'wide.png',
      mime_type: 'image/png',
      size_bytes: 500_000,
      created_ms: 2000,
      width: 1440,
      height: 900,
      thumb_url: `/imp/api/blobs/${idA}?w=320`,
    });
    assert.deepEqual(parsedThumb, {
      blobId: idA,
      name: 'wide.png',
      mime: 'image/png',
      size: 500_000,
      createdMs: 2000,
      width: 1440,
      height: 900,
      thumbUrl: `/imp/api/blobs/${idA}?w=320`,
    });
    for (const okThumb of [
      `/api/blobs/${idA}?thumb=1`,
      `/imp/api/blobs/${idA}?thumb=1&w=320`,
      `/api/blobs/${idA}?thumb=1&w=640`,
    ]) {
      assert.equal(
        wb.parseRecentAttachment({ id: idA, filename: 'w.png', mime_type: 'image/png', size_bytes: 10, thumb_url: okThumb })?.thumbUrl,
        okThumb,
        `expected accepted thumb_url: ${okThumb}`,
      );
    }
    for (const badThumb of [
      `https://evil.example/api/blobs/${idA}?w=320`,
      `//evil.example/api/blobs/${idA}?w=320`,
      `/api/blobs/${idB}?w=320`,
      `/api/blobs/${idA}?w=999`,
      `/api/blobs/${idA}?thumb=1&w=999`,
      `/api/blobs/${idA}?thumb=2`,
      `/imp/../api/blobs/${idA}?w=320`,
    ]) {
      assert.equal(
        wb.parseRecentAttachment({ id: idA, filename: 'w.png', mime_type: 'image/png', size_bytes: 10, thumb_url: badThumb })?.thumbUrl,
        undefined,
        `expected rejected thumb_url: ${badThumb}`,
      );
    }
    const parsedSvg = wb.parseRecentAttachment({
      id: idA,
      filename: 'vec.svg',
      mime_type: 'image/svg+xml',
      size_bytes: 100,
      width: 1000,
      height: 1000,
      thumb_url: `/api/blobs/${idA}?w=320`,
    });
    assert.equal(parsedSvg?.thumbUrl, undefined);
    assert.equal(parsedSvg?.width, undefined);

    // canPrefetchRecentAttachments gates on online, visibility, saveData, and 2g/slow-2g.
    assert.equal(wb.canPrefetchRecentAttachments({ online: true, hidden: false, navigator: { onLine: true, connection: { saveData: false, effectiveType: '4g' } } }), true);
    assert.equal(wb.canPrefetchRecentAttachments({ online: false }), false);
    assert.equal(wb.canPrefetchRecentAttachments({ hidden: true }), false);
    assert.equal(wb.canPrefetchRecentAttachments({ navigator: { onLine: false } }), false);
    assert.equal(wb.canPrefetchRecentAttachments({ navigator: { onLine: true, connection: { saveData: true, effectiveType: '4g' } } }), false);
    assert.equal(wb.canPrefetchRecentAttachments({ navigator: { onLine: true, connection: { effectiveType: '2g' } } }), false);
    assert.equal(wb.canPrefetchRecentAttachments({ navigator: { onLine: true, connection: { effectiveType: 'slow-2g' } } }), false);
    assert.equal(wb.canPrefetchRecentAttachments({ navigator: { onLine: true, connection: { type: 'none' } } }), false);

    // parseRecentAttachment accepts valid 64-hex records and rejects bad IDs, sizes, and secrets.
    const parsed = wb.parseRecentAttachment({
      id: idA,
      filename: 'dir/sub/photo.jpg',
      mime_type: 'IMAGE/JPEG; charset=binary',
      size_bytes: 3 * 1024 * 1024,
      created_ms: 1000,
      cached: true,
    });
    assert.deepEqual(parsed, {
      blobId: idA,
      name: 'photo.jpg',
      mime: 'image/jpeg',
      size: 3 * 1024 * 1024,
      createdMs: 1000,
      cached: true,
    });
    assert.equal(wb.parseRecentAttachment({ id: 'not-hex', filename: 'a.txt', size_bytes: 10 }), null);
    assert.equal(wb.parseRecentAttachment({ id: idA, filename: 'a.txt', size_bytes: 0 }), null);
    assert.equal(
      wb.parseRecentAttachment({ id: idA, filename: 'a.mp4', size_bytes: wb.MAX_ATTACHMENT_BYTES + 1 }),
      null,
    );
    for (const secret of [
      '.env', '.env.local', '.envrc', '.netrc', 'auth.json', 'id_rsa', 'id_ed25519.pub',
      'server.pem', 'tls.key', 'credentials.json', 'client_secret_9.json', 'github_token.txt',
      'api_key.txt', 'secrets.yaml', 'nested/.env',
    ]) {
      assert.equal(wb.isSensitiveRecentFilename(secret), true, `expected blocked: ${secret}`);
      assert.equal(wb.parseRecentAttachment({ id: idA, filename: secret, size_bytes: 12 }), null);
    }
    for (const ok of ['README.md', 'auth.rs', 'keyboard.ts', 'tokenizer.py', 'clip.mp4', 'shot.png']) {
      assert.equal(wb.isSensitiveRecentFilename(ok), false, `expected allowed: ${ok}`);
    }

    // mergeRecentAttachments dedupes, preserves max createdMs & cached=true, sorts newest first, and caps.
    const merged = wb.mergeRecentAttachments(
      [
        { blobId: idA, name: 'a.png', mime: 'image/png', size: 10, createdMs: 100, cached: false },
        { blobId: idB, name: 'b.mp4', mime: 'video/mp4', size: 20, createdMs: 300 },
      ],
      [
        { blobId: idA, name: 'a-old.png', mime: 'image/png', size: 10, createdMs: 250, cached: true },
        { blobId: idC, name: 'c.txt', mime: 'text/plain', size: 5, createdMs: 50 },
      ],
      2,
    );
    assert.deepEqual(merged.map((x) => [x.blobId, x.createdMs, x.cached]), [
      [idB, 300, undefined],
      [idA, 250, true],
    ]);

    // Preview MIME allowlist & icon classification.
    assert.equal(wb.classifyAttachmentPreviewKind('image/png'), 'image');
    assert.equal(wb.classifyAttachmentPreviewKind('image/svg+xml'), null);
    assert.equal(wb.classifyAttachmentPreviewKind('video/mp4'), 'video');
    assert.equal(wb.classifyAttachmentPreviewKind('video/quicktime'), 'video');
    assert.equal(wb.classifyAttachmentPreviewKind('text/html'), null);
    assert.equal(wb.resolveAttachmentIcon('image/heic', 'IMG_1.HEIC'), 'image');
    assert.equal(wb.resolveAttachmentIcon('video/webm', 'demo.webm'), 'video');
    assert.equal(wb.resolveAttachmentIcon('audio/mp4', 'memo.m4a'), 'mic');
    assert.equal(wb.resolveAttachmentIcon('text/plain', 'build.sh'), 'terminal');
    assert.equal(wb.resolveAttachmentIcon('text/plain', 'main.rs'), 'code');
    assert.equal(wb.resolveAttachmentIcon('application/pdf', 'spec.pdf'), 'file');

    // Mobile capture detection (coarse pointer, iOS/Android UA, iPadOS desktop UA, desktop false).
    assert.equal(wb.shouldUseMobileCapture(null), false);
    assert.equal(
      wb.shouldUseMobileCapture({
        matchMedia: () => ({ matches: false }),
        navigator: { userAgent: 'Mozilla/5.0 (X11; Linux x86_64)', maxTouchPoints: 0 },
      }),
      false,
    );
    assert.equal(
      wb.shouldUseMobileCapture({ matchMedia: (q) => ({ matches: q === '(pointer: coarse)' }) }),
      true,
    );
    assert.equal(
      wb.shouldUseMobileCapture({
        matchMedia: () => ({ matches: false }),
        navigator: { userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)', maxTouchPoints: 5 },
      }),
      true,
    );

    // E_OFFLINE_ONE_WAY is never treated as a retryable upload error.
    assert.equal(
      wb.isRetryableUploadError(new wb.AttachmentSourceError('Unavailable offline', { code: 'E_OFFLINE_ONE_WAY' })),
      false,
    );

    // Bounded FIFO concurrency limiter + queued abort without executing the canceled task.
    const limiter = wb.createConcurrencyLimiter(2);
    let active = 0;
    let peak = 0;
    const started: number[] = [];
    const gates: Array<() => void> = [];
    const makeTask = (n: number) => () => new Promise<number>((resolve) => {
      started.push(n);
      active += 1;
      peak = Math.max(peak, active);
      gates.push(() => {
        active -= 1;
        resolve(n);
      });
    });
    const p1 = limiter.run(makeTask(1));
    const p2 = limiter.run(makeTask(2));
    const ac3 = new AbortController();
    const p3 = limiter.run(makeTask(3), ac3.signal);
    const p4 = limiter.run(makeTask(4));
    await Promise.resolve();
    assert.deepEqual(started, [1, 2]);
    ac3.abort();
    await assert.rejects(p3, { name: 'AbortError' });
    gates.shift()!();
    await new Promise((r) => setTimeout(r, 0));
    assert.deepEqual(started, [1, 2, 4]);
    while (gates.length > 0) gates.shift()!();
    assert.deepEqual(await Promise.all([p1, p2, p4]), [1, 2, 4]);
    assert.equal(peak, 2);

    // Cached recents stay isolated per (instance, principal) OfflineCache and clear on sign-out.
    const { createIdbStorage } = await import('../../../../clients/web/core/dist/idb.js');
    const aliceCache = wb.createOfflineCache({
      idb: createIdbStorage({ instanceId: 'inst-a', principalHash: wb.computePrincipalHash('alice'), storeId: 'default', indexedDB: null }),
    });
    const bobCache = wb.createOfflineCache({
      idb: createIdbStorage({ instanceId: 'inst-a', principalHash: wb.computePrincipalHash('bob'), storeId: 'default', indexedDB: null }),
    });
    await aliceCache.putPage({
      key: wb.RECENT_ATTACHMENTS_SNAP_KEY,
      scopeKey: 'snap',
      kind: 'snap',
      payload: [{ blobId: idA, name: 'alice.png', mime: 'image/png', size: 10, createdMs: 1 }],
    });
    assert.equal(await bobCache.getPage(wb.RECENT_ATTACHMENTS_SNAP_KEY), null);
    assert.ok(await aliceCache.getPage(wb.RECENT_ATTACHMENTS_SNAP_KEY));
    await wb.performInstanceSignOut({
      instanceId: 'inst-a',
      indexedDB: null,
      localStorage: null,
      sessionStorage: null,
      serviceWorker: null,
      caches: null,
      offlineCache: aliceCache,
    });
    assert.equal(await aliceCache.getPage(wb.RECENT_ATTACHMENTS_SNAP_KEY), null);

    // createHttpWorkbenchBackend.fetchRecentAttachments uses cache: 'no-cache' (enabling ETag/304)
    // and forwards optional non-default store_id + low prefetch priority.
    const backendCalls: Array<{ url: string; init?: RequestInit }> = [];
    const httpBe = wb.createHttpWorkbenchBackend(async (input, init) => {
      backendCalls.push({ url: String(input), ...(init ? { init } : {}) });
      return new Response(JSON.stringify({ ok: true, store_id: 'other', items: [] }), {
        status: 200,
        headers: { 'content-type': 'application/json', etag: 'W/"recents:1:2"' },
      });
    });
    await httpBe.fetchRecentAttachments!({ limit: 8, storeId: 'other', priority: 'low' });
    await httpBe.checkBlobExists!(idA, undefined, 'other');
    assert.equal(backendCalls[0]!.url, '/api/attachments/recent?limit=8&store_id=other');
    assert.equal(backendCalls[0]!.init?.cache, 'no-cache');
    assert.equal(backendCalls[0]!.init?.priority, 'low');
    assert.equal(backendCalls[1]!.url, `/api/blobs/${idA}?store_id=other`);
    assert.equal(backendCalls[1]!.init?.method, 'HEAD');
  });

  it('consolidates tray sources action visibility and opens the device Files selector directly with safe fallbacks', async () => {
    const uploadAndBrowse = wb.parseAttachmentSourceDescriptor({
      plugin: 'alpha',
      id: 'files',
      label: 'Files',
      icon: 'file',
      browse: true,
      upload: true,
    })!;
    const uploadOnly = wb.parseAttachmentSourceDescriptor({
      plugin: 'alpha',
      id: 'drop',
      label: 'Drop',
      icon: 'upload',
      browse: false,
      upload: true,
    })!;
    const browseOnly = wb.parseAttachmentSourceDescriptor({
      plugin: 'notes',
      id: 'snippets',
      label: 'Snippets',
      icon: 'code',
      browse: true,
      upload: false,
    })!;
    const customPick = {
      ...uploadAndBrowse,
      key: 'clip:quick',
      plugin: 'clip',
      id: 'quick',
      pick: async () => [],
    };
    assert.equal(wb.shouldShowAttachmentSourcesAction([]), false);
    assert.equal(wb.shouldShowAttachmentSourcesAction([uploadAndBrowse]), false);
    assert.equal(wb.shouldShowAttachmentSourcesAction([uploadOnly]), false);
    assert.equal(wb.shouldShowAttachmentSourcesAction([browseOnly]), true);
    assert.equal(wb.shouldShowAttachmentSourcesAction([customPick]), true);
    assert.equal(wb.shouldShowAttachmentSourcesAction([uploadAndBrowse, browseOnly]), true);

    const makeInput = () => {
      const calls: Array<{ accept: string; value: string }> = [];
      return {
        accept: 'stale/*',
        value: 'C:\\fakepath\\old.txt',
        calls,
        click() {
          calls.push({ accept: this.accept, value: this.value });
        },
      };
    };

    // 1. Direct showOpenFilePicker is invoked synchronously with { multiple: true } and returns picked files.
    const f1 = new File(['hello'], 'hello.txt', { type: 'text/plain' });
    const f2 = new File(['png'], 'shot.png', { type: 'image/png' });
    const seenOpts: unknown[] = [];
    let seenThis: unknown = null;
    const inp1 = makeInput();
    const view1: Record<string, unknown> = {
      isSecureContext: true,
      navigator: { userActivation: { isActive: true } },
      showOpenFilePicker(this: unknown, opts?: unknown) {
        seenThis = this;
        seenOpts.push(opts);
        return Promise.resolve([
          { name: 'hello.txt', getFile: async () => f1 },
          { name: 'shot.png', getFile: async () => f2 },
        ]);
      },
    };
    view1['self'] = view1;
    view1['top'] = view1;
    const p1 = wb.openDeviceFilePicker({ view: view1, fallbackInput: inp1 });
    assert.equal(seenOpts.length, 1, 'showOpenFilePicker must be invoked synchronously inside the gesture');
    assert.equal(seenThis, view1);
    assert.deepEqual(seenOpts[0], { multiple: true });
    assert.deepEqual(await p1, { kind: 'picked', files: [f1, f2], errors: [] });
    assert.equal(inp1.calls.length, 0);

    // 2. AbortError (user cancel) and empty selection never trigger the fallback <input type="file">.
    const inpCancel = makeInput();
    const cancelRes = await wb.openDeviceFilePicker({
      view: {
        isSecureContext: true,
        navigator: { userActivation: { isActive: true } },
        showOpenFilePicker: async () => { throw new DOMException('The user aborted a request.', 'AbortError'); },
      },
      fallbackInput: inpCancel,
    });
    assert.deepEqual(cancelRes, { kind: 'cancelled' });
    const emptyRes = await wb.openDeviceFilePicker({
      view: {
        isSecureContext: true,
        navigator: { userActivation: { isActive: true } },
        showOpenFilePicker: async () => [],
      },
      fallbackInput: inpCancel,
    });
    assert.deepEqual(emptyRes, { kind: 'cancelled' });
    assert.equal(inpCancel.calls.length, 0);

    // 3. Unavailable, insecure, cross-origin, inactive userActivation, filtered accept, and preferFallback
    //    all fall back synchronously to <input type="file"> with reason='unavailable'.
    let pickerCalls = 0;
    const neverPicker = async () => { pickerCalls += 1; return []; };
    const crossOriginTop = {};
    Object.defineProperty(crossOriginTop, 'location', {
      get() { throw new DOMException('Blocked cross-origin frame', 'SecurityError'); },
    });
    const crossOriginView: Record<string, unknown> = {
      isSecureContext: true,
      top: crossOriginTop,
      navigator: { userActivation: { isActive: true } },
      showOpenFilePicker: neverPicker,
    };
    crossOriginView['self'] = crossOriginView;
    const fallbackCases: Array<{
      label: string;
      view: Record<string, unknown> | null;
      accept?: string;
      preferFallback?: boolean;
      expectedAccept: string;
    }> = [
      { label: 'null view', view: null, expectedAccept: '' },
      { label: 'missing API', view: { isSecureContext: true }, expectedAccept: '' },
      { label: 'insecure', view: { isSecureContext: false, showOpenFilePicker: neverPicker }, expectedAccept: '' },
      { label: 'cross-origin iframe', view: crossOriginView, expectedAccept: '' },
      {
        label: 'no user activation',
        view: { isSecureContext: true, navigator: { userActivation: { isActive: false } }, showOpenFilePicker: neverPicker },
        expectedAccept: '',
      },
      {
        label: 'filtered accept',
        view: { isSecureContext: true, navigator: { userActivation: { isActive: true } }, showOpenFilePicker: neverPicker },
        accept: '.md,.txt',
        expectedAccept: '.md,.txt',
      },
      {
        label: 'preferFallback',
        view: { isSecureContext: true, navigator: { userActivation: { isActive: true } }, showOpenFilePicker: neverPicker },
        preferFallback: true,
        expectedAccept: '',
      },
    ];
    for (const tc of fallbackCases) {
      const inp = makeInput();
      const pending = wb.openDeviceFilePicker({
        view: tc.view,
        fallbackInput: inp,
        accept: tc.accept,
        preferFallback: tc.preferFallback,
      });
      assert.deepEqual(inp.calls, [{ accept: tc.expectedAccept, value: '' }], `${tc.label}: synchronous fallback`);
      assert.deepEqual(await pending, { kind: 'fallback', reason: 'unavailable', activationExpired: false }, tc.label);
    }
    assert.equal(pickerCalls, 0);

    // 4. Policy/security rejections (sync & async) fall back when activation remains active,
    //    and report activationExpired=true without clicking when activation expired.
    for (const name of ['SecurityError', 'NotAllowedError', 'NotSupportedError'] as const) {
      const inpActive = makeInput();
      const resActive = await wb.openDeviceFilePicker({
        view: {
          isSecureContext: true,
          navigator: { userActivation: { isActive: true } },
          showOpenFilePicker: name === 'SecurityError'
            ? () => { throw new DOMException('blocked', name); }
            : async () => { throw new DOMException('blocked', name); },
        },
        fallbackInput: inpActive,
      });
      assert.deepEqual(resActive, { kind: 'fallback', reason: 'blocked', activationExpired: false }, name);
      assert.deepEqual(inpActive.calls, [{ accept: '', value: '' }], name);
    }
    const activation = { isActive: true };
    const inpExpired = makeInput();
    const resExpired = await wb.openDeviceFilePicker({
      view: {
        isSecureContext: true,
        navigator: { userActivation: activation },
        showOpenFilePicker: async () => {
          activation.isActive = false;
          throw new DOMException('policy blocked', 'NotAllowedError');
        },
      },
      fallbackInput: inpExpired,
    });
    assert.deepEqual(resExpired, { kind: 'fallback', reason: 'blocked', activationExpired: true });
    assert.equal(inpExpired.calls.length, 0);

    // Unexpected errors propagate rather than being silently swallowed.
    await assert.rejects(
      wb.openDeviceFilePicker({
        view: {
          isSecureContext: true,
          navigator: { userActivation: { isActive: true } },
          showOpenFilePicker: async () => { throw new TypeError('boom'); },
        },
        fallbackInput: makeInput(),
      }),
      { name: 'TypeError', message: 'boom' },
    );

    // 5. Partial handle.getFile() failure keeps fulfilled siblings without reopening fallback input.
    const inpPartial = makeInput();
    const partial = await wb.openDeviceFilePicker({
      view: {
        isSecureContext: true,
        navigator: { userActivation: { isActive: true } },
        showOpenFilePicker: async () => [
          { name: 'hello.txt', getFile: async () => f1 },
          { name: 'gone.pdf', getFile: async () => { throw new DOMException('File missing', 'NotFoundError'); } },
        ],
      },
      fallbackInput: inpPartial,
    });
    assert.deepEqual(partial, {
      kind: 'picked',
      files: [f1],
      errors: ["Cannot read 'gone.pdf': File missing"],
    });
    assert.equal(inpPartial.calls.length, 0);

    // 6. Aborting signal before or during picker resolution drops results and skips fallback.
    const acPre = new AbortController();
    acPre.abort();
    const inpAbort = makeInput();
    assert.deepEqual(
      await wb.openDeviceFilePicker({ view: null, fallbackInput: inpAbort, signal: acPre.signal }),
      { kind: 'cancelled' },
    );
    const acMid = new AbortController();
    let resolveMid!: (handles: Array<{ name: string; getFile: () => Promise<File> }>) => void;
    const midPromise = wb.openDeviceFilePicker({
      view: {
        isSecureContext: true,
        navigator: { userActivation: { isActive: true } },
        showOpenFilePicker: () => new Promise((r) => { resolveMid = r; }),
      },
      fallbackInput: inpAbort,
      signal: acMid.signal,
    });
    acMid.abort();
    resolveMid([{ name: 'hello.txt', getFile: async () => f1 }]);
    assert.deepEqual(await midPromise, { kind: 'cancelled' });
    assert.equal(inpAbort.calls.length, 0);
  });

  it('15. clamps feedback screenshot zoom/pan bounds and preserves cursor/pinch focal points (task-6339)', async () => {
    const fb = await import('../feedback.ts');
    assert.equal(fb.FEEDBACK_ZOOM_MIN, 1);
    assert.equal(fb.FEEDBACK_ZOOM_MAX, 5);
    assert.ok(fb.FEEDBACK_ZOOM_STEP > 1);

    // Letterboxed portrait canvas (200x400) inside wider stage (600x400).
    const m = { viewW: 600, viewH: 400, baseW: 200, baseH: 400 };
    assert.deepEqual(fb.clampFeedbackZoomPan({ zoom: 0.2, panX: 99, panY: -99 }, m), { zoom: 1, panX: 0, panY: 0 });
    assert.deepEqual(fb.clampFeedbackZoomPan({ zoom: Number.NaN, panX: Number.POSITIVE_INFINITY, panY: 5 }, m), { zoom: 1, panX: 0, panY: 0 });
    // At 2x: scaled is 400x800 -> X still fits inside 600 (maxPanX=0), Y overflows by 400 (maxPanY=200).
    assert.deepEqual(fb.clampFeedbackZoomPan({ zoom: 2, panX: 120, panY: 500 }, m), { zoom: 2, panX: 0, panY: 200 });
    assert.deepEqual(fb.clampFeedbackZoomPan({ zoom: 2, panX: -120, panY: -500 }, m), { zoom: 2, panX: 0, panY: -200 });
    // Above max zoom clamps to 5x: scaled is 1000x2000 -> maxPanX=200, maxPanY=800.
    assert.deepEqual(fb.clampFeedbackZoomPan({ zoom: 12, panX: 999, panY: -999 }, m), { zoom: 5, panX: 200, panY: -800 });

    // Cursor-centered focal-point invariance on full-bleed stage (400x300).
    const full = { viewW: 400, viewH: 300, baseW: 400, baseH: 300 };
    const fx = 80;
    const fy = -50;
    const z1 = fb.zoomFeedbackAtPoint({ zoom: 1, panX: 0, panY: 0 }, 2.5, fx, fy, full);
    assert.equal(z1.zoom, 2.5);
    assert.ok(Math.abs((fx - z1.panX) / z1.zoom - fx) < 1e-6);
    assert.ok(Math.abs((fy - z1.panY) / z1.zoom - fy) < 1e-6);

    // Two-finger pinch moving midpoint from (fx, fy) to (nfx, nfy) keeps same image point under midpoint.
    const nfx = 40;
    const nfy = -20;
    const z2 = fb.zoomFeedbackAtPoint(z1, 3.0, fx, fy, full, nfx, nfy);
    assert.equal(z2.zoom, 3.0);
    assert.ok(Math.abs((nfx - z2.panX) / z2.zoom - (fx - z1.panX) / z1.zoom) < 1e-6);
    assert.ok(Math.abs((nfy - z2.panY) / z2.zoom - (fy - z1.panY) / z1.zoom) < 1e-6);

    // Zooming back to 1x snaps pan strictly to (0, 0).
    assert.deepEqual(fb.zoomFeedbackAtPoint(z2, 1, nfx, nfy, full), { zoom: 1, panX: 0, panY: 0 });
  });

  it('16. resolves platform-aware feedback footer shortcut affordances & submit-key guards (task-5)', async () => {
    const fb = await import('../feedback.ts');

    const mac = fb.getFeedbackActionAffordances('mac', false);
    assert.deepEqual(mac, {
      platform: 'mac',
      submitBadge: '⌘↵',
      submitAriaLabel: 'Send feedback (Command+Enter)',
      submitTitle: 'Send feedback (⌘↵)',
      submitKeyShortcuts: 'Meta+Enter',
      cancelBadge: 'Esc',
      cancelAriaLabel: 'Cancel feedback (Escape)',
      cancelTitle: 'Cancel feedback (Esc)',
      cancelKeyShortcuts: 'Escape',
    });

    const other = fb.getFeedbackActionAffordances('other', false);
    assert.deepEqual(other, {
      platform: 'other',
      submitBadge: 'Ctrl+↵',
      submitAriaLabel: 'Send feedback (Ctrl+Enter)',
      submitTitle: 'Send feedback (Ctrl+↵)',
      submitKeyShortcuts: 'Control+Enter',
      cancelBadge: 'Esc',
      cancelAriaLabel: 'Cancel feedback (Escape)',
      cancelTitle: 'Cancel feedback (Esc)',
      cancelKeyShortcuts: 'Escape',
    });

    const touch = fb.getFeedbackActionAffordances('mac', true);
    assert.equal(touch.submitAriaLabel, 'Send feedback');
    assert.equal(touch.submitTitle, 'Send feedback');
    assert.equal(touch.cancelAriaLabel, 'Cancel feedback');
    assert.equal(touch.cancelTitle, 'Cancel feedback');

    const dictDesktop = fb.getFeedbackActionAffordances('other', false, true);
    assert.equal(dictDesktop.cancelAriaLabel, 'Cancel dictation (Escape)');
    assert.equal(dictDesktop.cancelTitle, 'Cancel dictation (Esc)');
    assert.equal(dictDesktop.submitAriaLabel, 'Send feedback (Ctrl+Enter)');
    const dictTouch = fb.getFeedbackActionAffordances('mac', true, true);
    assert.equal(dictTouch.cancelAriaLabel, 'Cancel dictation');
    assert.equal(dictTouch.cancelTitle, 'Cancel dictation');

    const base = {
      key: 'Enter',
      metaKey: false,
      ctrlKey: false,
      altKey: false,
      shiftKey: false,
      isComposing: false,
      keyCode: 13,
      repeat: false,
      defaultPrevented: false,
    };
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, metaKey: true }), true);
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, ctrlKey: true }), true);
    assert.equal(fb.isFeedbackSubmitKeyEvent(base), false, 'plain Enter must not submit');
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, metaKey: true, ctrlKey: true }), false, 'Ctrl+Cmd+Enter must not submit');
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, metaKey: true, shiftKey: true }), false);
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, ctrlKey: true, altKey: true }), false);
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, metaKey: true, isComposing: true }), false, 'IME composition must block submit');
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, ctrlKey: true, keyCode: 229 }), false, 'IME keyCode 229 must block submit');
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, metaKey: true, repeat: true }), false, 'key repeat must block submit');
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, ctrlKey: true, defaultPrevented: true }), false);
    assert.equal(fb.isFeedbackSubmitKeyEvent({ ...base, key: 'Escape', metaKey: true }), false);

    // Keep JS matchMedia predicate aligned with feedback.css and confirm legacy class removal.
    const css = readFileSync(resolve(WB_UI, 'feedback.css'), 'utf8');
    assert.equal(css.includes(`@media ${fb.FEEDBACK_TOUCH_ACTIONS_MEDIA}`), true, 'feedback.css must match FEEDBACK_TOUCH_ACTIONS_MEDIA');
    assert.equal(css.includes('imp-wb-fb-submit-ext'), false, 'legacy imp-wb-fb-submit-ext rule should be deleted');
    assert.equal(css.includes('imp-wb-fb-action-label'), false, 'legacy imp-wb-fb-action-label text-button rule should be deleted');
  });

  it('17. renders always-visible icon-only topbar Refresh button with update-ready indicator, SW observer, a11y & double-tap guard (task-18)', async () => {
    const { signal } = await import('@imp/core/reactive');

    type Listener = (ev: { type: string; detail: number; target: unknown; preventDefault: () => void }) => void;
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      className = '';
      id = '';
      type = '';
      title = '';
      name = '';
      size = '';
      textContent = '';
      hidden = false;
      disabled = false;
      inert = false;
      tabIndex = 0;
      parentNode: FakeEl | null = null;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      children: FakeEl[] = [];
      private readonly listeners = new Map<string, Set<Listener>>();

      constructor(tag: string, doc: FakeDoc) {
        this.tagName = tag.toUpperCase();
        this.ownerDocument = doc;
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      append(...nodes: FakeEl[]): void {
        for (const n of nodes) {
          n.parentNode = this;
          this.children.push(n);
        }
      }
      appendChild(n: FakeEl): FakeEl { this.append(n); return n; }
      insertBefore(n: FakeEl, ref: FakeEl | null): FakeEl {
        n.parentNode = this;
        const idx = ref ? this.children.indexOf(ref) : -1;
        if (idx >= 0) this.children.splice(idx, 0, n);
        else this.children.push(n);
        return n;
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
      fireClick(detail = 1): boolean {
        let prevented = false;
        const ev = { type: 'click', detail, target: this, preventDefault: () => { prevented = true; } };
        for (const fn of [...(this.listeners.get('click') ?? [])]) fn(ev);
        return prevented;
      }
      allText(): string {
        return this.textContent + this.children.map((c) => c.allText()).join('');
      }
    }
    class FakeDoc {
      readonly documentElement = { dir: 'ltr' };
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
      createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(tag, this); }
    }

    const doc = new FakeDoc();
    const root = doc.createElement('div');
    const view = signal('chat');
    const slots = signal<readonly import('../index.ts').ChromeSlotContribution[]>([]);
    const updateAvailable = signal<string | null>(null);
    const ac = new AbortController();
    let reloadCalls = 0;

    wb.mountWorkbenchTopbar(root as unknown as HTMLElement, {
      view,
      slots,
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true }) } as unknown as import('@imp/core/dispatch').Dispatcher,
      signal: ac.signal,
      updateAvailable,
      onReload: () => { reloadCalls++; },
    });

    const bar = root.children[0]!;
    assert.equal(bar.children.length, 4, 'topbar mounts Back button, breadcrumb nav, right cluster, and Back tooltip (no brand logo)');
    assert.equal(bar.children.some((c) => c.getAttribute('data-imp-logo-mark') !== null), false);
    const backBtn = bar.children[0]!;
    assert.equal(backBtn.tagName, 'BUTTON');
    assert.equal(backBtn.id, wb.BACK_BUTTON_ID);
    assert.equal(backBtn.dataset['part'], 'nav-back');
    assert.equal(backBtn.dataset['action'], 'nav-back');
    assert.equal(backBtn.dataset['slotId'], undefined, 'Back button must not count as a nav/status slot');
    assert.equal(backBtn.disabled, true, 'Back defaults to disabled when canGoBack is omitted');
    assert.equal(backBtn.getAttribute('aria-disabled'), 'true');
    assert.equal(backBtn.getAttribute('aria-label'), 'Back');
    assert.equal(backBtn.allText().trim(), '', 'Back button must be strictly icon-only');
    assert.equal(backBtn.children[0]!.name, 'arrow-left');
    const titleNav = bar.children[1]!;
    assert.equal(titleNav.dataset['part'], 'context-title');
    const crumbList = titleNav.children[0]!;
    const right = bar.children[2]!;
    assert.equal(right.className, 'imp-wb-topbar-right');
    const backTip = bar.children[3]!;
    assert.equal(backTip.tagName, 'IMP-TOOLTIP');
    assert.equal(backTip.getAttribute('anchor'), wb.BACK_BUTTON_ID);
    assert.equal(backTip.getAttribute('placement'), 'bottom-start');
    assert.equal(backTip.getAttribute('text'), 'Back');
    assert.equal(right.children.length, 2, 'status toolbar + single reload button');
    assert.equal(right.children[0]!.dataset['part'], 'top-status', 'status slots sit before rightmost reload button');

    const btn = right.children[1]!;
    assert.equal(btn.tagName, 'BUTTON');
    assert.equal(btn.type, 'button');
    assert.equal(btn.className, 'imp-wb-icon-btn imp-wb-reload-btn');
    assert.equal(btn.dataset['action'], 'reload-ui');
    assert.equal(btn.dataset['slotId'], undefined, 'reload button must not count as a nav/status slot');
    assert.equal(btn.allText().trim(), '', 'reload button must have zero visible text label');
    assert.equal(btn.getAttribute('aria-label'), 'Refresh');
    assert.equal(btn.title, 'Refresh');
    assert.equal(btn.getAttribute('aria-busy'), null);

    const icon = btn.children[0]!;
    const pip = btn.children[1]!;
    assert.equal(icon.tagName, 'IMP-ICON');
    assert.equal(icon.name, 'refresh-cw');
    assert.equal(icon.size, 'md');
    assert.equal(icon.getAttribute('aria-hidden'), 'true');
    assert.equal(pip.className, 'imp-wb-slot-pip');
    assert.equal(pip.getAttribute('aria-hidden'), 'true');

    // Always visible across EVERY view (even without feedback or top-status slots) for null/empty/whitespace
    // updateAvailable, with "Refresh" label and hidden update-ready indicator pip.
    for (const emptyVal of [null, '', '   ']) {
      updateAvailable.value = emptyVal;
      for (const v of ['chat', 'quota', 'agents', 'settings', 'chat']) {
        view.value = v;
        assert.equal(btn.hidden, false, `refresh button must stay visible on view=${v} when updateAvailable=${JSON.stringify(emptyVal)}`);
        assert.equal(pip.hidden, true);
        assert.equal(btn.dataset['updateReady'], undefined);
        assert.equal(btn.getAttribute('aria-label'), 'Refresh');
        assert.equal(btn.title, 'Refresh');
        assert.equal(right.hidden, false, 'right cluster stays visible for always-visible refresh button');
      }
    }

    // Sibling top-status slot mounts before the always-visible refresh button.
    slots.value = [
      { id: 'test.one', plugin: 'test', region: 'top-status', order: 10, icon: 'info', ariaLabel: 'Info', action: { kind: 'command', commandId: 'test.info' } },
    ];
    assert.equal(right.hidden, false);
    assert.equal(btn.hidden, false);
    assert.equal(right.children[1], btn);

    // Reactive update-ready cue & pip when updateAvailable flips, preserving breadcrumb node identity & zero text.
    const crumbNodeBefore = crumbList.children[0];
    updateAvailable.value = 'deadbeef01234567';
    assert.equal(btn.hidden, false);
    assert.equal(pip.hidden, false);
    assert.equal(right.hidden, false);
    assert.equal(btn.dataset['updateReady'], 'true');
    assert.equal(btn.allText().trim(), '');
    assert.equal(btn.getAttribute('aria-label'), 'Reload to update');
    assert.equal(btn.title, 'Reload to update');
    assert.equal(crumbList.children[0], crumbNodeBefore, 'showing update indicator must not rebuild breadcrumbs');

    slots.value = [];
    assert.equal(right.hidden, false, 'right cluster remains visible while refresh button is shown');
    updateAvailable.value = null;
    assert.equal(btn.hidden, false);
    assert.equal(pip.hidden, true);
    assert.equal(btn.dataset['updateReady'], undefined);
    assert.equal(btn.getAttribute('aria-label'), 'Refresh');
    assert.equal(btn.title, 'Refresh');
    assert.equal(right.hidden, false);
    assert.equal(crumbList.children[0], crumbNodeBefore, 'clearing update indicator must not rebuild breadcrumbs');

    // Click when up to date triggers onReload once, marks disabled + aria-busy="true", and blocks rapid duplicate taps.
    assert.equal(btn.fireClick(1), true);
    assert.equal(btn.disabled, true);
    assert.equal(btn.getAttribute('aria-busy'), 'true');
    assert.equal(btn.dataset['loading'], 'true');
    assert.equal(reloadCalls, 1);
    btn.fireClick(1);
    btn.fireClick(0);
    assert.equal(reloadCalls, 1, 'duplicate rapid clicks must be ignored while reloading');
    ac.abort();

    // Without onReload or updateAvailable, keyboard activation (detail === 0) dispatches workbench.reload with source='keyboard'.
    const root2 = doc.createElement('div');
    const ac2 = new AbortController();
    const dispatched: Array<{ id: string; source?: string }> = [];
    wb.mountWorkbenchTopbar(root2 as unknown as HTMLElement, {
      view: signal('chat'),
      slots: signal([]),
      navigateView: () => {},
      dispatcher: {
        dispatch: async (id: string, _args: unknown, meta?: { source?: string }) => {
          dispatched.push({ id, source: meta?.source });
          return { ok: true };
        },
      } as unknown as import('@imp/core/dispatch').Dispatcher,
      signal: ac2.signal,
    });
    const btn2 = root2.children[0]!.children[2]!.children[1]!;
    assert.equal(btn2.hidden, false);
    btn2.fireClick(0);
    btn2.fireClick(0);
    assert.deepEqual(dispatched, [{ id: 'workbench.reload', source: 'keyboard' }]);
    assert.equal(btn2.disabled, true);
    assert.equal(btn2.getAttribute('aria-busy'), 'true');
    ac2.abort();

    // Topbar omits any dedicated Servers button next to Refresh; onReload resolving false clears busy state.
    const root3 = doc.createElement('div');
    const ac3 = new AbortController();
    wb.mountWorkbenchTopbar(root3 as unknown as HTMLElement, {
      view: signal('chat'),
      slots: signal([]),
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true }) } as unknown as import('@imp/core/dispatch').Dispatcher,
      onReload: async () => false,
      signal: ac3.signal,
    });
    const right3 = root3.children[0]!.children[2]!;
    assert.equal(
      right3.children.some((c) => c.dataset['action'] === 'open-instance-switcher'),
      false,
      'topbar must not mount a dedicated Servers/switcher button next to Refresh',
    );
    const relBtn3 = right3.children[1]!;
    assert.equal(relBtn3.dataset['action'], 'reload-ui');
    relBtn3.fireClick(1);
    assert.equal(relBtn3.disabled, true);
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(relBtn3.disabled, false);
    assert.equal(relBtn3.getAttribute('aria-busy'), null);
    ac3.abort();

    // Active server update (updateRunning / sync.serverUpdating) spins reload-ui, keeps it visible & clickable
    // to open Settings -> Updates, and composes cleanly with an overlapping manual onReload.
    {
      const root4 = doc.createElement('div');
      const ac4 = new AbortController();
      const updateRunning = signal(false);
      const serverUpdating = signal(false);
      type TopbarOpts = Parameters<typeof wb.mountWorkbenchTopbar>[1];
      const viewActions = signal<NonNullable<TopbarOpts['viewActions']>['value']>([
        { id: 'refresh', ariaLabel: 'Refresh list', icon: 'refresh-cw', role: 'refresh', action: 'refresh-list', onActivate: () => {} },
      ]);
      const syncSig = signal({ phase: 'live' as const, storeId: 'default', lastSeq: 1, pendingCount: 0, conflictCount: 0, unknownCount: 0, failedCount: 0, authRequired: false });
      const outboxSig = signal([]);
      let opened = 0;
      let reloads = 0;
      let finishReload: ((v: boolean) => void) | null = null;
      wb.mountWorkbenchTopbar(root4 as unknown as HTMLElement, {
        view: signal('tasks'),
        viewActions,
        slots: signal([]),
        navigateView: () => {},
        dispatcher: { dispatch: async () => ({ ok: true }) } as unknown as TopbarOpts['dispatcher'],
        updateRunning,
        onOpenUpdates: () => { opened++; },
        onReload: () => { reloads++; return new Promise<boolean>((r) => { finishReload = r; }); },
        sync: {
          state: { sync: syncSig, outbox: outboxSig, retryNow: () => {}, retryEntry: async () => {}, discardEntry: async () => {} },
          serverUpdating,
        } as unknown as NonNullable<TopbarOpts['sync']>,
        signal: ac4.signal,
      });
      const right4 = root4.children[0]!.children[2]!;
      const relBtn4 = right4.children.find((c) => c.dataset['action'] === 'reload-ui')!;
      assert.equal(relBtn4.hidden, true, 'hidden while idle when view supplies refresh');
      assert.equal(relBtn4.dataset['loading'], undefined);
      assert.equal(relBtn4.getAttribute('aria-busy'), null);

      updateRunning.value = true;
      assert.equal(relBtn4.hidden, false, 'unhides while server update is running');
      assert.equal(relBtn4.disabled, false, 'stays clickable to inspect update progress');
      assert.equal(relBtn4.dataset['loading'], 'true');
      assert.equal(relBtn4.getAttribute('aria-busy'), 'true');
      assert.equal(relBtn4.getAttribute('aria-label'), 'Updating server \u2014 open Settings');
      assert.equal(relBtn4.title, 'Updating server \u2014 open Settings');
      relBtn4.fireClick(1);
      assert.equal(opened, 1, 'clicking spinning update refresh opens Settings -> Updates');
      assert.equal(reloads, 0, 'does not trigger full UI reload mid-update');

      // Reconnecting signal alone also keeps reload-ui spinning until cleared.
      serverUpdating.value = true;
      updateRunning.value = false;
      assert.equal(relBtn4.dataset['loading'], 'true');
      assert.equal(relBtn4.getAttribute('aria-busy'), 'true');
      serverUpdating.value = false;
      assert.equal(relBtn4.dataset['loading'], undefined);
      assert.equal(relBtn4.getAttribute('aria-busy'), null);
      assert.equal(relBtn4.getAttribute('aria-label'), 'Refresh');
      assert.equal(relBtn4.hidden, true);

      // Overlapping manual onReload and updateRunning never drop busy state prematurely.
      viewActions.value = [];
      relBtn4.fireClick(1);
      assert.equal(reloads, 1);
      assert.equal(relBtn4.disabled, true);
      updateRunning.value = true;
      updateRunning.value = false;
      assert.equal(relBtn4.dataset['loading'], 'true', 'stays busy while manual reload is still pending');
      assert.equal(relBtn4.getAttribute('aria-busy'), 'true');
      updateRunning.value = true;
      finishReload!(false);
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(relBtn4.disabled, false);
      assert.equal(relBtn4.dataset['loading'], 'true', 'stays busy while server update is still running');
      assert.equal(relBtn4.getAttribute('aria-busy'), 'true');
      updateRunning.value = false;
      assert.equal(relBtn4.dataset['loading'], undefined);
      assert.equal(relBtn4.getAttribute('aria-busy'), null);
      ac4.abort();
    }

    // Host-provided Servers descriptor starts unpinned (Available) and is pinnable on switcher.v1 hosts only.
    {
      const pm = await import('../pages.ts');
      const webNav = pm.resolveWorkbenchNav([pm.SETTINGS_PAGE_DESCRIPTOR, pm.DRAFTS_PAGE_DESCRIPTOR], null);
      assert.equal(webNav.unpinned.some((p) => p.id === pm.SERVERS_PAGE_ID), false);
      const iosPages = [pm.SETTINGS_PAGE_DESCRIPTOR, pm.DRAFTS_PAGE_DESCRIPTOR, pm.SERVERS_PAGE_DESCRIPTOR];
      const iosNav = pm.resolveWorkbenchNav(iosPages, null);
      assert.deepEqual(iosNav.pinned.map((p) => p.id), ['settings']);
      assert.deepEqual(iosNav.unpinned.map((p) => p.id), ['drafts', 'servers']);
      const pinMut = pm.setWorkbenchNavPinned(iosPages, null, pm.SERVERS_PAGE_ID, true);
      assert.equal(pinMut.changed, true);
      assert.equal(pm.resolveWorkbenchNav(iosPages, pinMut.layout).pinned.some((p) => p.id === 'servers'), true);
      assert.equal(pm.resolveWorkbenchNav([pm.SETTINGS_PAGE_DESCRIPTOR, pm.DRAFTS_PAGE_DESCRIPTOR], pinMut.layout).pinned.some((p) => p.id === 'servers'), false);
    }

    // Topbar Back button (task-391): reactive canGoBack, pointer/keyboard dispatch, tooltip dismiss,
    // breadcrumb DOM preservation, and safe focus rescue that yields to async nav-origin restoration.
    {
      const { RTL_FLIP_ICONS } = await import('@imp/components/icon');
      assert.equal(RTL_FLIP_ICONS.has('arrow-left'), true, 'arrow-left uses imp-icon single RTL flip');
      const bDoc = new FakeDoc() as FakeDoc & { activeElement: FakeEl | null; body: FakeEl };
      bDoc.body = bDoc.createElement('body');
      bDoc.activeElement = bDoc.body;
      const attachFocus = (el: FakeEl): void => {
        const f = el as FakeEl & {
          nodeType?: number; isConnected?: boolean; inert?: boolean; tabIndex?: number;
          hasAttribute?: (k: string) => boolean; toggleAttribute?: (k: string, force?: boolean) => boolean;
          focus?: () => void; blur?: () => void;
          querySelectorAll?: (sel: string) => FakeEl[];
        };
        f.nodeType = 1;
        f.isConnected = true;
        f.inert = false;
        f.hasAttribute = (k: string) => el.getAttribute(k) !== null;
        f.toggleAttribute = (k: string, force?: boolean) => {
          const next = force ?? el.getAttribute(k) === null;
          if (next) el.setAttribute(k, '');
          else el.removeAttribute(k);
          return next;
        };
        Object.defineProperty(f, 'parentElement', { get: () => el.parentNode, configurable: true });
        f.focus = () => { if (!el.disabled && !el.hidden) bDoc.activeElement = el; };
        f.blur = () => { if (bDoc.activeElement === el) bDoc.activeElement = bDoc.body; };
        f.querySelectorAll = (sel: string) => {
          if (sel !== 'button') return [];
          const out: FakeEl[] = [];
          const walk = (n: FakeEl): void => {
            for (const c of n.children) {
              if (c.tagName === 'BUTTON') out.push(c);
              walk(c);
            }
          };
          walk(el);
          return out;
        };
      };
      const origCreate = bDoc.createElement.bind(bDoc);
      bDoc.createElement = (tag: string) => {
        const el = origCreate(tag);
        attachFocus(el);
        return el;
      };
      const bRoot = bDoc.createElement('div');
      const canGoBack = signal(false);
      const crumbs = signal<readonly import('../topbar.ts').BreadcrumbSegment[]>([
        { label: 'Chat', action: { onActivate: () => {}, hasPopup: 'dialog', expanded: false } },
        { label: 'main' },
      ]);
      const bDispatched: Array<{ id: string; source?: string }> = [];
      let restoreTarget: FakeEl | null = null;
      const bAc = new AbortController();
      wb.mountWorkbenchTopbar(bRoot as unknown as HTMLElement, {
        view: signal('chat'),
        canGoBack,
        breadcrumbs: crumbs,
        slots: signal([]),
        navigateView: () => {},
        dispatcher: {
          dispatch: async (id: string, _args: unknown, meta?: { source?: string }) => {
            bDispatched.push({ id, source: meta?.source });
            canGoBack.value = false;
            if (restoreTarget) {
              const t = restoreTarget;
              queueMicrotask(() => {
                if (bDoc.activeElement === bDoc.body || bDoc.activeElement === null) {
                  (t as FakeEl & { focus: () => void }).focus();
                }
              });
            }
            return { ok: true };
          },
        } as unknown as import('@imp/core/dispatch').Dispatcher,
        signal: bAc.signal,
      });
      const bBar = bRoot.children[0]!;
      const bBtn = bBar.children[0]! as FakeEl & { focus: () => void };
      const bTitle = bBar.children[1]!;
      const bRight = bBar.children[2]!;
      const bTip = bBar.children[3]! as FakeEl & { matches?: (s: string) => boolean; hidePopover?: () => void };
      const bCrumbBefore = bTitle.children[0]!.children[0]!;
      const flushMicro = async (): Promise<void> => {
        await Promise.resolve();
        await Promise.resolve();
        await Promise.resolve();
      };

      // Disabled at root: click is ignored and tooltip is suppressed.
      assert.equal(bBtn.disabled, true);
      assert.equal(bBtn.getAttribute('aria-disabled'), 'true');
      assert.notEqual(bTip.getAttribute('disabled'), null);
      bBtn.fireClick(1);
      assert.deepEqual(bDispatched, []);

      // Enable -> preserves button & breadcrumb identity; click dismisses open tooltip & rescues focus to breadcrumb root button.
      canGoBack.value = true;
      assert.equal(bBtn.disabled, false);
      assert.equal(bBtn.getAttribute('aria-disabled'), 'false');
      assert.equal(bTip.getAttribute('disabled'), null);
      assert.equal(bBar.children[0], bBtn);
      assert.equal(bTitle.children[0]!.children[0], bCrumbBefore);
      let tipOpen = true;
      let tipHides = 0;
      bTip.matches = (s) => s === ':popover-open' && tipOpen;
      bTip.hidePopover = () => { tipOpen = false; tipHides++; };
      bTip.setAttribute('open', '');
      bBtn.focus();
      bBtn.fireClick(0);
      assert.equal(bBtn.disabled, true);
      assert.equal(bBtn.getAttribute('aria-disabled'), 'true');
      assert.equal(bTip.getAttribute('open'), null);
      assert.equal(tipHides, 1);
      assert.notEqual(bDoc.activeElement, bBtn, 'focus leaves disabled Back immediately');
      await flushMicro();
      assert.equal(bDoc.activeElement, bCrumbBefore.children[0], 'focus rescues to breadcrumb root button when no origin restores');

      // Yields cleanly when goBack() schedules a 1-microtask origin focus restore.
      const origin = bDoc.createElement('button');
      restoreTarget = origin;
      canGoBack.value = true;
      bBtn.focus();
      bBtn.fireClick(1);
      await flushMicro();
      assert.equal(bDoc.activeElement, origin, 'focus rescue yields to navigation origin restoration');

      // Depth-1 view without interactive breadcrumb falls back to first enabled topbar button (reload-ui).
      restoreTarget = null;
      crumbs.value = [{ label: 'Settings' }];
      canGoBack.value = true;
      bBtn.focus();
      bBtn.fireClick(0);
      await flushMicro();
      assert.equal(bDoc.activeElement, bRight.children[1], 'focus rescues to enabled reload button when breadcrumb is static');

      // Does not steal focus when Back was not focused.
      canGoBack.value = true;
      (origin as FakeEl & { focus: () => void }).focus();
      canGoBack.value = false;
      await flushMicro();
      assert.equal(bDoc.activeElement, origin);

      assert.deepEqual(bDispatched, [
        { id: 'workbench.nav.back', source: 'keyboard' },
        { id: 'workbench.nav.back', source: 'pointer' },
        { id: 'workbench.nav.back', source: 'keyboard' },
      ]);
      bAc.abort();
    }

    // Hot-reload controller clears a server-reported update if server reverts to loadedBuildId,
    // without clearing an independent Service Worker update indicator.
    {
      const upd = signal<string | null>(null);
      let clears = 0;
      const ctrl = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        flushDraft: () => {},
        swapStylesheets: () => {},
        performReload: async () => {},
        onClearUpdatePrompt: () => { clears++; },
        updateAvailable: upd,
        storage: null,
      });
      assert.equal(ctrl.handleServerBuild('eeee5555bbbb2222'), 'prompted');
      assert.equal(upd.value, 'eeee5555bbbb2222');
      assert.equal(ctrl.handleServerBuild('aaaa1111bbbb2222'), 'noop');
      assert.equal(upd.value, null, 'reverting to loadedBuildId clears server-reported update');
      assert.equal(clears, 1, 'reverting to loadedBuildId clears active update toast');
      assert.equal(ctrl.notifyStagedUpdate('sw-waiting'), 'prompted');
      assert.equal(ctrl.handleServerBuild('aaaa1111bbbb2222'), 'noop');
      assert.equal(upd.value, 'sw-waiting', 'matching server build does not wipe SW-reported update');
    }

    // observeServiceWorkerUpdates detects UPDATE_READY, waiting SW, and updatefound -> installed (only when controlled),
    // ignores current/empty versions, and respects AbortSignal teardown.
    {
      const flush = (): Promise<void> => new Promise((r) => setTimeout(r, 0));
      class FakeTarget {
        private readonly map = new Map<string, Set<(ev: unknown) => void>>();
        addEventListener(type: string, fn: (ev: unknown) => void, opts?: { signal?: AbortSignal }): void {
          if (opts?.signal?.aborted) return;
          let set = this.map.get(type);
          if (!set) { set = new Set(); this.map.set(type, set); }
          set.add(fn);
          opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
        }
        emit(type: string, ev: unknown = {}): void {
          for (const fn of [...(this.map.get(type) ?? [])]) fn(ev);
        }
      }
      const makeWorker = (state: string) => Object.assign(new FakeTarget(), { state });
      const installing = makeWorker('installing');
      const reg1 = Object.assign(new FakeTarget(), { waiting: makeWorker('installed'), installing: null as ReturnType<typeof makeWorker> | null });
      const reg2 = Object.assign(new FakeTarget(), { waiting: null, installing: null as ReturnType<typeof makeWorker> | null });

      // Uncontrolled first install must not trigger update icon for waiting/installed worker.
      const uncontrolledSeen: string[] = [];
      const swUncontrolled = Object.assign(new FakeTarget(), {
        controller: null,
        getRegistrations: async () => [reg1],
      });
      wb.observeServiceWorkerUpdates({
        serviceWorker: swUncontrolled as unknown as ServiceWorkerContainer,
        onUpdateReady: (v) => uncontrolledSeen.push(v),
      });
      await flush();
      assert.deepEqual(uncontrolledSeen, []);

      // Controlled page surfaces waiting worker, updatefound -> installed, and new UPDATE_READY messages.
      const seen: string[] = [];
      const swAc = new AbortController();
      const swControlled = Object.assign(new FakeTarget(), {
        controller: {},
        getRegistrations: async () => [reg1, reg2],
      });
      wb.observeServiceWorkerUpdates({
        serviceWorker: swControlled as unknown as ServiceWorkerContainer,
        isCurrentVersion: (v) => v === 'cur-build' || v === 'cur-manifest',
        onUpdateReady: (v) => seen.push(v),
        signal: swAc.signal,
      });
      await flush();
      assert.deepEqual(seen, ['sw-waiting']);

      swControlled.emit('message', { data: { type: 'AUTH_PURGED' } });
      swControlled.emit('message', { data: { type: 'UPDATE_READY', uiVersion: '   ' } });
      swControlled.emit('message', { data: { type: 'UPDATE_READY', uiVersion: 'cur-build' } });
      swControlled.emit('message', { data: { type: 'UPDATE_READY', uiVersion: 'cur-manifest' } });
      swControlled.emit('message', { data: { type: 'UPDATE_READY', uiVersion: ' next-build ' } });
      assert.deepEqual(seen, ['sw-waiting', 'next-build']);

      reg2.installing = installing;
      reg2.emit('updatefound');
      assert.deepEqual(seen, ['sw-waiting', 'next-build']);
      installing.state = 'installed';
      installing.emit('statechange');
      assert.deepEqual(seen, ['sw-waiting', 'next-build', 'sw-waiting']);

      swAc.abort();
      swControlled.emit('message', { data: { type: 'UPDATE_READY', uiVersion: 'after-abort' } });
      assert.deepEqual(seen, ['sw-waiting', 'next-build', 'sw-waiting']);
    }

    // Legacy text-pill CSS rules removed; [hidden] display:none inside @layer widgets & <=768px touch target retained.
    const topbarCss = readFileSync(resolve(WB_UI, 'topbar.css'), 'utf8');
    assert.equal(topbarCss.includes('imp-wb-reload-label'), false, 'legacy reload label CSS must be deleted');
    assert.equal(topbarCss.includes('imp-wb-reload-dot'), false, 'legacy reload dot CSS must be deleted');
    assert.match(topbarCss, /\.imp-wb-topbar-right\[hidden\]\s*\{\s*display:\s*none;\s*\}/);
    assert.match(topbarCss, /\.imp-wb-icon-btn\[hidden\]\s*\{\s*display:\s*none;\s*\}/);
    assert.match(topbarCss, /@media\s*\(max-width:\s*768px\)\s*\{[\s\S]*?\.imp-wb-reload-btn\s*\{[\s\S]*?min-inline-size:\s*var\(--imp-touch-min\);[\s\S]*?min-block-size:\s*var\(--imp-touch-min\);/);
  });

  it('18. validates monospace lowercase i logo colors, contrast, glyph parity, and live DOM icon updates (task-6391)', async () => {
    const settings = await import('../settings.ts');

    // Canonical 64x64 glyph path, dot geometry, and cache revision stay verbatim aligned with clients/web/src/logo.rs.
    const logoRs = readFileSync(resolve(REPO_ROOT, 'clients/web/src/logo.rs'), 'utf8');
    assert.equal(
      logoRs.includes(`"${settings.LOGO_GLYPH_BODY_PATH}"`),
      true,
      'LOGO_GLYPH_BODY_PATH must match clients/web/src/logo.rs verbatim',
    );
    assert.equal(
      logoRs.includes(`pub const LOGO_ASSET_REV: &str = "${settings.LOGO_ASSET_REV}";`),
      true,
      'LOGO_ASSET_REV must match clients/web/src/logo.rs verbatim',
    );
    assert.equal(
      logoRs.includes(`LOGO_GLYPH_DOT_X: u32 = ${String(settings.LOGO_GLYPH_DOT.x)};`)
        && logoRs.includes(`LOGO_GLYPH_DOT_Y: u32 = ${String(settings.LOGO_GLYPH_DOT.y)};`)
        && logoRs.includes(`LOGO_GLYPH_DOT_SIZE: u32 = ${String(settings.LOGO_GLYPH_DOT.width)};`)
        && settings.LOGO_GLYPH_DOT.width === settings.LOGO_GLYPH_DOT.height
        && logoRs.includes(`LOGO_GLYPH_DOT_RX: &str = "${String(settings.LOGO_GLYPH_DOT.rx)}";`),
      true,
      'LOGO_GLYPH_DOT must match clients/web/src/logo.rs verbatim',
    );
    assert.equal(
      logoRs.includes(`pub const DEFAULT_LOGO_FG: &str = "${settings.DEFAULT_LOGO_FG}";`)
        && logoRs.includes(`pub const DEFAULT_LOGO_BG: &str = "${settings.DEFAULT_LOGO_BG}";`)
        && logoRs.includes(`pub const DEFAULT_LOGO_ACCENT: &str = "${settings.DEFAULT_LOGO_ACCENT}";`),
      true,
      'DEFAULT_LOGO_{FG,BG,ACCENT} (M2 Pure Mono Dark) must match clients/web/src/logo.rs verbatim',
    );

    // Superseded static logo assets are removed from clients/web/static/.
    for (const removed of [
      'icon.svg',
      'favicon.ico',
      'apple-touch-icon.png',
      'icon-192.png',
      'icon-512.png',
      'icon-512-maskable.png',
    ]) {
      assert.equal(existsSync(resolve(REPO_ROOT, 'clients/web/static', removed)), false, `stale clients/web/static/${removed} must be deleted`);
    }

    // Strict #RGB / #RRGGBB normalization & injection rejection.
    assert.equal(settings.normalizeLogoHexColor('#fafaf9'), '#fafaf9');
    assert.equal(settings.normalizeLogoHexColor('  #FAFAF9 '), '#fafaf9');
    assert.equal(settings.normalizeLogoHexColor('#0fA'), '#00ffaa');
    assert.equal(settings.normalizeLogoHexColor('#123'), '#112233');
    for (const bad of [
      '',
      '   ',
      'fafaf9',
      '#12',
      '#1234',
      '#12345',
      '#1234567',
      '#12345678',
      '#gggggg',
      '#fff\n',
      '\t#fff',
      '#fff\u0000',
      '"><script>alert(1)</script>',
      'url(javascript:alert(1))',
      'red',
      'rgb(0,0,0)',
    ]) {
      assert.equal(settings.normalizeLogoHexColor(bad), null, `must reject invalid color ${JSON.stringify(bad)}`);
    }

    // WCAG 2.1 contrast & cache key.
    const defContrast = settings.logoContrastRatio('#fafaf9', '#18181b');
    assert.ok(defContrast !== null && defContrast >= 16.9, `default contrast must be WCAG AAA, got ${String(defContrast)}`);
    assert.equal(settings.logoContrastRatio('#000', '#fff'), 21);
    const lowContrast = settings.logoContrastRatio('#2a2a2e', '#18181b');
    assert.ok(lowContrast !== null && lowContrast < 3, `expected low contrast < 3, got ${String(lowContrast)}`);
    assert.equal(settings.logoContrastRatio('bad', '#18181b'), null);
    assert.equal(settings.logoCacheKey('#fff', '#18181B'), 'ffffff-18181b-ffffff-r3');
    assert.equal(settings.logoCacheKey('#FAFAF9', '#18181B', '#17A3A2'), 'fafaf9-18181b-17a3a2-r3');
    assert.equal(settings.logoCacheKey('#fff', 'nope'), null);
    assert.equal(settings.logoCacheKey('#fff', '#18181b', 'nope'), null);

    // Wide-gamut display-p3 & sRGB token -> hex conversion + live theme-reactive palette parity.
    assert.equal(settings.themeColorTokenToHex('#21252b'), '#21252b');
    assert.equal(settings.themeColorTokenToHex('color(display-p3 0 0 0)'), '#000000');
    assert.equal(settings.themeColorTokenToHex('color(display-p3 1 1 1)'), '#ffffff');
    assert.equal(settings.themeColorTokenToHex('color(display-p3 0.1304 0.145 0.1674)'), '#20252b');
    assert.equal(settings.themeColorTokenToHex('url(javascript:alert(1))'), null);
    assert.deepEqual(
      settings.resolveThemeLogoColors({ id: 'default', scheme: 'dark', contrast: 'normal', colors: { '--imp-bg': '#08090a', '--imp-fg': '#e9eaec' } as never }),
      { fg: '#fafaf9', bg: '#18181b', accent: '#fafaf9' },
    );
    assert.deepEqual(
      settings.resolveThemeLogoColors({ id: 'default', scheme: 'light', contrast: 'normal', colors: { '--imp-bg': '#f7f7f5', '--imp-fg': '#141517' } as never }),
      { fg: '#18181b', bg: '#fafaf9', accent: '#18181b' },
    );
    assert.deepEqual(
      settings.resolveThemeLogoColors(
        { id: 'warm-paper', scheme: 'light', contrast: 'normal', colors: { '--imp-bg': '#efe9e0', '--imp-fg': '#1f1610' } as never },
        { accent: '#17A3A2' },
      ),
      { fg: '#1f1610', bg: '#efe9e0', accent: '#17a3a2' },
    );
    assert.deepEqual(
      settings.resolveStaticLogoColors({ fg: '#18181b', bg: '#fafaf9' }),
      { fg: '#18181b', bg: '#fafaf9', accent: '#18181b' },
    );

    // Live DOM update of <link rel="icon">, <link rel="apple-touch-icon">, and [data-imp-logo-mark].
    const mkEl = (initial: Record<string, string> = {}, children: Record<string, Array<{ setAttribute(k: string, v: string): void; getAttribute(k: string): string | null }>> = {}) => {
      const attrs = new Map<string, string>(Object.entries(initial));
      return {
        attrs,
        getAttribute: (k: string) => attrs.get(k) ?? null,
        setAttribute: (k: string, v: string) => { attrs.set(k, v); },
        removeAttribute: (k: string) => { attrs.delete(k); },
        querySelectorAll: (sel: string) => children[sel] ?? [],
      };
    };
    const png192Link = mkEl({ rel: 'icon', type: 'image/png', sizes: '192x192', href: '/icon-192.png?v=fafaf9-18181b-fafaf9-r3' });
    const png512Link = mkEl({ rel: 'icon', type: 'image/png', sizes: '512x512', href: '/icon-512.png?v=fafaf9-18181b-fafaf9-r3' });
    const svgLink = mkEl({ rel: 'icon', type: 'image/svg+xml', sizes: 'any', href: '/favicon.svg?v=fafaf9-18181b-fafaf9-r3' });
    const icoLink = mkEl({ rel: 'icon', type: 'image/x-icon', href: '/favicon.ico?v=fafaf9-18181b-fafaf9-r3' });
    const appleLink = mkEl({ rel: 'apple-touch-icon', sizes: '180x180', href: '/apple-touch-icon.png?v=fafaf9-18181b-fafaf9-r3' });
    const imgMark = mkEl({ src: '/favicon.svg?v=fafaf9-18181b-fafaf9-r3' });
    const bgPart = mkEl({ 'data-logo-part': 'bg' });
    const dotPart = mkEl({ 'data-logo-part': 'dot' });
    const fgPart = mkEl({ 'data-logo-part': 'fg' });
    const ringPart = mkEl({ 'data-logo-part': 'ring' });
    const svgMark = Object.assign(mkEl(), { children: [bgPart, ringPart, dotPart, fgPart] });
    const fakeDoc = {
      documentElement: mkEl(),
      head: { append: () => { throw new Error('should reuse existing icon link'); } },
      createElement: () => mkEl(),
      querySelector: () => null,
      querySelectorAll: (sel: string) => {
        if (sel === 'link[rel="icon"]') return [png192Link, png512Link, svgLink, icoLink];
        if (sel === 'link[rel="apple-touch-icon"]') return [appleLink];
        if (sel === 'img[data-imp-logo-mark]') return [imgMark];
        if (sel === 'svg[data-imp-logo-mark]') return [svgMark];
        return [];
      },
    } as unknown as Document;

    // Invalid input is a strict no-op.
    assert.equal(settings.applyLogoColorsToDocument('"><svg>', '#18181b', fakeDoc), false);
    assert.equal(svgLink.getAttribute('href'), '/favicon.svg?v=fafaf9-18181b-fafaf9-r3');

    // Light background gets subtle black inset hairline; PNG icon links keep type/sizes.
    assert.equal(settings.applyLogoColorsToDocument('#111', '#f8f5ef', fakeDoc), true);
    assert.equal(png192Link.getAttribute('href'), '/icon-192.png?v=111111-f8f5ef-111111-r3');
    assert.equal(png192Link.getAttribute('type'), 'image/png');
    assert.equal(png192Link.getAttribute('sizes'), '192x192');
    assert.equal(png512Link.getAttribute('href'), '/icon-512.png?v=111111-f8f5ef-111111-r3');
    assert.equal(png512Link.getAttribute('type'), 'image/png');
    assert.equal(svgLink.getAttribute('href'), '/favicon.svg?v=111111-f8f5ef-111111-r3');
    assert.equal(svgLink.getAttribute('sizes'), 'any');
    assert.equal(icoLink.getAttribute('href'), '/favicon.ico?v=111111-f8f5ef-111111-r3');
    assert.equal(appleLink.getAttribute('href'), '/apple-touch-icon.png?v=111111-f8f5ef-111111-r3');
    assert.equal(imgMark.getAttribute('src'), '/favicon.svg?v=111111-f8f5ef-111111-r3');
    assert.equal(bgPart.getAttribute('fill'), '#f8f5ef');
    assert.equal(dotPart.getAttribute('fill'), '#111111');
    assert.equal(fgPart.getAttribute('fill'), '#111111');
    assert.equal(ringPart.getAttribute('stroke'), 'black');
    assert.equal(ringPart.getAttribute('stroke-opacity'), '0.14');

    // Explicit cursor accent tints dot independently while static PNGs stay M2 on theme switches.
    assert.equal(settings.applyLogoColorsToDocument('#fafaf9', '#18181b', '#17a3a2', fakeDoc), true);
    assert.equal(svgLink.getAttribute('href'), '/favicon.svg?v=fafaf9-18181b-17a3a2-r3');
    assert.equal(dotPart.getAttribute('fill'), '#17a3a2');
    assert.equal(fgPart.getAttribute('fill'), '#fafaf9');
    assert.equal(ringPart.getAttribute('stroke'), 'white');
    assert.equal(ringPart.getAttribute('stroke-opacity'), '0.16');
    settings.setLogoColorOverrides({}, fakeDoc);
    assert.equal(png512Link.getAttribute('href'), '/icon-512.png?v=fafaf9-18181b-fafaf9-r3');
    settings.syncThemeLogoToDocument(
      { id: 'terminal', scheme: 'dark', contrast: 'normal', colors: { '--imp-bg': '#050907', '--imp-fg': '#e5edea' } as never },
      fakeDoc,
    );
    assert.equal(svgLink.getAttribute('href'), '/favicon.svg?v=e5edea-050907-e5edea-r3');
    assert.equal(png512Link.getAttribute('href'), '/icon-512.png?v=fafaf9-18181b-fafaf9-r3', 'static PWA link stays M2');
    assert.equal(bgPart.getAttribute('fill'), '#18181b', 'theme sync leaves Settings preview SVG untouched');
    assert.equal(fgPart.getAttribute('fill'), '#fafaf9');
    assert.equal(dotPart.getAttribute('fill'), '#17a3a2');
    assert.equal(settings.applyLogoColorsToDocument('#ffffff', '#3b82f6', fakeDoc), true);
    assert.equal(ringPart.getAttribute('stroke'), 'none');

    // Missing <link rel="icon"> is created in document.head with sizes="any".
    const appended: Array<ReturnType<typeof mkEl>> = [];
    const emptyDoc = {
      head: { append: (el: ReturnType<typeof mkEl>) => { appended.push(el); } },
      createElement: () => mkEl(),
      querySelector: () => null,
      querySelectorAll: () => [],
    } as unknown as Document;
    assert.equal(settings.applyLogoColorsToDocument('#fef3c7', '#1e3a5f', emptyDoc), true);
    assert.equal(appended.length, 1);
    assert.equal(appended[0]!.getAttribute('href'), '/favicon.svg?v=fef3c7-1e3a5f-fef3c7-r3');
    assert.equal(appended[0]!.getAttribute('type'), 'image/svg+xml');
    assert.equal(appended[0]!.getAttribute('sizes'), 'any');
  });

  it('19. validates imp-workbench-view-actions and reconciles inline topbar actions + depth-1 tabs cleanly (task-6409)', async () => {
    const { signal } = await import('@imp/core/reactive');
    assert.equal(wb.WORKBENCH_VIEW_ACTIONS_EVENT, 'imp-workbench-view-actions');
    assert.equal(wb.parseWorkbenchViewActions(null), null);
    assert.equal(wb.parseWorkbenchViewActions({ actions: 'nope' }), null);
    assert.equal(wb.parseWorkbenchViewActions({ tabs: { items: [] } }), null);
    assert.equal(wb.parseWorkbenchViewActions({ tabs: { items: 'bad', onChange: () => {} } }), null);

    const noop = (): void => {};
    const onTab = (): void => {};
    const parsed = wb.parseWorkbenchViewActions({
      actions: [
        { id: ' add ', icon: ' plus ', ariaLabel: ' Add item ', title: ' Create ', action: ' add-item ', part: ' add ', hasPopup: 'dialog', pressed: false, loading: false, disabled: false, indicator: true, onActivate: noop },
        { id: 'add', icon: 'trash', ariaLabel: 'Duplicate', onActivate: noop },
        { id: '', icon: 'plus', ariaLabel: 'Missing id', onActivate: noop },
        { id: 'bad-cb', icon: 'plus', ariaLabel: 'Bad cb', onActivate: 'nope' },
        { id: 'san', icon: 'file', ariaLabel: 'Sanitize', hasPopup: 'grid', loading: 'yes', pressed: 1, indicator: '1', onTriggerChange: 42, onActivate: noop },
      ],
      tabs: {
        ariaLabel: ' Scope ',
        value: 'slots',
        items: [
          { id: ' all ', label: ' All ' },
          { id: 'slots', label: 'Slots', count: ' 4 ' },
          { id: 'slots', label: 'Dup' },
          { id: 'empty', label: '   ' },
        ],
        onChange: onTab,
      },
    });
    assert.ok(parsed);
    assert.equal(parsed.actions.length, 2);
    assert.equal(parsed.actions[0]!.id, 'add');
    assert.equal(parsed.actions[0]!.icon, 'plus');
    assert.equal(parsed.actions[0]!.ariaLabel, 'Add item');
    assert.equal(parsed.actions[0]!.title, 'Create');
    assert.equal(parsed.actions[0]!.action, 'add-item');
    assert.equal(parsed.actions[0]!.part, 'add');
    assert.equal(parsed.actions[0]!.hasPopup, 'dialog');
    assert.equal(parsed.actions[0]!.indicator, true);
    assert.equal(parsed.actions[1]!.id, 'san');
    assert.equal(parsed.actions[1]!.hasPopup, undefined);
    assert.equal(parsed.actions[1]!.loading, undefined);
    assert.equal(parsed.actions[1]!.pressed, undefined);
    assert.equal(parsed.actions[1]!.indicator, undefined);
    assert.equal(parsed.actions[1]!.onTriggerChange, undefined);
    assert.ok(parsed.tabs);
    assert.equal(parsed.tabs.ariaLabel, 'Scope');
    assert.equal(parsed.tabs.value, 'slots');
    assert.deepEqual(parsed.tabs.items, [
      { id: 'all', label: 'All' },
      { id: 'slots', label: 'Slots', count: '4' },
    ]);

    const cleared = wb.parseWorkbenchViewActions({ actions: [], tabs: null });
    assert.ok(cleared);
    assert.equal(cleared.actions.length, 0);
    assert.equal(cleared.tabs, null);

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
      hidden = false;
      disabled = false;
      inert = false;
      tabIndex = 0;
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get firstElementChild(): FakeEl | null { return this.children[0] ?? null; }
      get nextSibling(): FakeEl | null {
        if (!this.parentNode) return null;
        const i = this.parentNode.children.indexOf(this);
        return i >= 0 ? (this.parentNode.children[i + 1] ?? null) : null;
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
      focus(): void { this.ownerDocument.activeElement = this; }
      fireClick(): void {
        const ev = { type: 'click', detail: 1, target: this, preventDefault: () => {} };
        for (const fn of [...(this.listeners.get('click') ?? [])]) fn(ev);
      }
    }
    class FakeDoc {
      readonly documentElement = { dir: 'ltr' };
      activeElement: FakeEl | null = null;
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
      createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(tag, this); }
    }

    const doc = new FakeDoc();
    const root = doc.createElement('div');
    const view = signal('quota');
    const breadcrumbs = signal<ReadonlyArray<{ label: string }>>([{ label: 'Quota' }]);
    const viewActions = signal<readonly TopbarViewAction[]>([]);
    const viewTabs = signal<TopbarViewTabs | null>(null);
    const updateAvailable = signal<string | null>(null);
    const fbEnabled = signal(false);
    const ac = new AbortController();

    wb.mountWorkbenchTopbar(root as unknown as HTMLElement, {
      view,
      breadcrumbs,
      viewActions,
      viewTabs,
      updateAvailable,
      slots: signal([]),
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true }) } as unknown as Dispatcher,
      signal: ac.signal,
      feedback: { enabled: fbEnabled, open: signal(false) },
    });

    const bar = root.children[0]!;
    assert.equal(bar.children.length, 4);
    assert.equal(bar.children[0]!.dataset['part'], 'nav-back');
    assert.equal(bar.children[1]!.dataset['part'], 'context-title');
    const right = bar.children[2]!;
    assert.equal(right.hidden, false, 'right cluster stays visible for always-visible reload-ui');
    assert.equal(right.children.length, 2, 'view-actions stays detached when empty');
    assert.equal(bar.dataset['hasTabs'], undefined);

    let clicks = 0;
    const triggers: unknown[] = [];
    const onTrigger = (el: HTMLButtonElement | null): void => { triggers.push(el); };
    const onActivate = (): void => { clicks += 1; };
    viewActions.value = [{
      id: 'refresh',
      icon: 'refresh-cw',
      action: 'refresh-quota',
      ariaLabel: 'Refresh quota',
      onActivate,
      onTriggerChange: onTrigger,
    }];
    fbEnabled.value = true;
    assert.equal(right.hidden, false);
    assert.deepEqual(
      right.children.map((c) => c.dataset['part'] || c.dataset['action']),
      ['view-actions', 'top-status', 'reload-ui', 'feedback-trigger'],
      'view-actions mounts left of status, reload-ui, and fixed trailing feedback trigger',
    );
    const reloadBtn = right.children[2]!;
    assert.equal(reloadBtn.hidden, true, 'redundant shell reload-ui hides when view supplies refresh and no update is pending');
    updateAvailable.value = 'cafe1234';
    assert.equal(reloadBtn.hidden, false, 'shell reload-ui unhides when updateAvailable is set so user can reload to update');
    updateAvailable.value = null;
    assert.equal(reloadBtn.hidden, true, 'shell reload-ui hides again once updateAvailable clears');
    const actionsEl = right.children[0]!;
    const btn1 = actionsEl.children[0]!;
    assert.equal(btn1.getAttribute('data-action'), 'refresh-quota');
    assert.equal(triggers.length, 1);
    assert.equal(triggers[0], btn1);
    btn1.fireClick();
    assert.equal(clicks, 1);

    // Loading update preserves button DOM identity & focusability (aria-disabled, not disabled) and blocks duplicate clicks.
    viewActions.value = [{
      id: 'refresh',
      icon: 'refresh-cw',
      action: 'refresh-quota',
      ariaLabel: 'Refreshing quota…',
      loading: true,
      onActivate,
      onTriggerChange: onTrigger,
    }];
    assert.equal(actionsEl.children[0], btn1, 'in-place update preserves DOM identity & focus');
    assert.equal(btn1.disabled, false, 'loading-only action stays focusable so focus is not dropped to body');
    assert.equal(btn1.getAttribute('aria-disabled'), 'true');
    assert.equal(btn1.getAttribute('aria-busy'), 'true');
    assert.equal(btn1.dataset['loading'], 'true');
    btn1.fireClick();
    assert.equal(clicks, 1, 'loading button ignores clicks');

    // Explicit disabled: true sets native disabled; clearing loading/disabled restores interactive state.
    viewActions.value = [{
      id: 'refresh',
      icon: 'refresh-cw',
      action: 'refresh-quota',
      ariaLabel: 'Refresh quota',
      disabled: true,
      loading: true,
      onActivate,
      onTriggerChange: onTrigger,
    }];
    assert.equal(btn1.disabled, true);
    assert.equal(btn1.getAttribute('aria-disabled'), null);
    btn1.fireClick();
    assert.equal(clicks, 1);

    viewActions.value = [{
      id: 'refresh',
      icon: 'refresh-cw',
      action: 'refresh-quota',
      ariaLabel: 'Refresh quota',
      loading: false,
      onActivate,
      onTriggerChange: onTrigger,
    }];
    assert.equal(btn1.disabled, false);
    assert.equal(btn1.getAttribute('aria-disabled'), null);
    assert.equal(btn1.getAttribute('aria-busy'), null);
    assert.equal(btn1.dataset['loading'], undefined);

    // Inline tabs mount between title and right cluster at depth=1 and detach at depth>1.
    const picked: string[] = [];
    viewTabs.value = {
      ariaLabel: 'Quota pool scope',
      value: 'slots',
      items: [{ id: 'all', label: 'All' }, { id: 'slots', label: 'Slots', count: '4' }],
      onChange: (id) => picked.push(id),
    };
    assert.equal(bar.dataset['hasTabs'], 'true');
    assert.equal(bar.children.length, 5);
    const tabsEl = bar.children[2]!;
    assert.equal(tabsEl.dataset['part'], 'view-tabs');
    assert.equal(tabsEl.children[0]!.getAttribute('aria-selected'), 'false');
    assert.equal(tabsEl.children[1]!.getAttribute('aria-selected'), 'true');
    assert.equal(tabsEl.children[1]!.tabIndex, 0);
    assert.equal(tabsEl.children[0]!.tabIndex, -1);
    tabsEl.children[0]!.fireClick();
    assert.deepEqual(picked, ['all']);

    // Live count update preserves tab button DOM identity without hijacking scroll; overflow toggles edge fades & reveals selection.
    const tabAll = tabsEl.children[0]!;
    const tabSlots = tabsEl.children[1]!;
    let revealed = 0;
    Object.assign(tabsEl, { clientWidth: 160, scrollWidth: 320, scrollLeft: 40 });
    Object.assign(tabAll, { scrollIntoView: () => { revealed += 1; } });
    Object.assign(tabSlots, { scrollIntoView: () => { revealed += 1; } });
    viewTabs.value = {
      ariaLabel: 'Quota pool scope',
      value: 'slots',
      items: [{ id: 'all', label: 'All' }, { id: 'slots', label: 'Slots', count: '5' }],
      onChange: (id) => picked.push(id),
    };
    assert.equal(tabsEl.children[0], tabAll, 'count update preserves tab DOM identity');
    assert.equal(tabsEl.children[1], tabSlots, 'count update preserves selected tab DOM identity');
    assert.equal(tabSlots.children[1]!.textContent, '5');
    assert.equal(revealed, 0, 'count-only update does not hijack horizontal tab scroll');
    assert.equal(tabsEl.hasAttribute('data-fade-start'), true);
    assert.equal(tabsEl.hasAttribute('data-fade-end'), true);
    viewTabs.value = {
      ariaLabel: 'Quota pool scope',
      value: 'all',
      items: [{ id: 'all', label: 'All' }, { id: 'slots', label: 'Slots', count: '5' }],
      onChange: (id) => picked.push(id),
    };
    assert.equal(revealed, 1, 'selection change reveals active tab inside overflowing strip');
    const fireOnTabs = (type: string, target: FakeEl = tabsEl, extra: Record<string, unknown> = {}): void => {
      for (const fn of [...(tabsEl.listeners.get(type) ?? [])]) fn({ type, target, ...extra });
    };
    const prevBtnCtor = Object.getOwnPropertyDescriptor(globalThis, 'HTMLButtonElement');
    Object.defineProperty(globalThis, 'HTMLButtonElement', { value: FakeEl, configurable: true, writable: true });
    try {
      fireOnTabs('pointerdown', tabSlots);
      fireOnTabs('focusin', tabSlots);
      assert.equal(revealed, 1, 'pointer-triggered focusin waits for click so tab does not shift under pointer');
      fireOnTabs('pointerup', tabSlots);
      fireOnTabs('keydown', tabAll, { key: 'Tab' });
      fireOnTabs('focusin', tabSlots);
      assert.equal(revealed, 2, 'keyboard focusin reveals focused tab immediately');
    } finally {
      if (prevBtnCtor) Object.defineProperty(globalThis, 'HTMLButtonElement', prevBtnCtor);
      else Reflect.deleteProperty(globalThis, 'HTMLButtonElement');
    }

    breadcrumbs.value = [{ label: 'Quota' }, { label: 'Slot 1' }];
    assert.equal(bar.children.length, 4, 'depth>1 detaches inline view-tabs so detail breadcrumb gets full width');
    assert.equal(bar.dataset['hasTabs'], undefined);
    assert.equal(tabsEl.hasAttribute('data-fade-start'), false);
    assert.equal(tabsEl.hasAttribute('data-fade-end'), false);
    breadcrumbs.value = [{ label: 'Quota' }];
    assert.equal(bar.children.length, 5, 'returning to depth=1 restores inline view-tabs');

    // Switching views with the same action id isolates DOM nodes and notifies prior onTriggerChange(null).
    view.value = 'agents';
    const btn2 = actionsEl.children[0]!;
    assert.notEqual(btn2, btn1);
    assert.equal(triggers.includes(null), true);

    // Non-refresh view action (e.g. Settings View TOML) keeps shell reload-ui visible.
    view.value = 'settings';
    viewActions.value = [{
      id: 'view-toml',
      icon: 'file',
      action: 'view-toml',
      ariaLabel: 'View TOML',
      onActivate,
    }];
    assert.equal(reloadBtn.hidden, false, 'non-refresh view actions keep shell reload-ui visible');

    // Clearing actions with feedback disabled keeps right cluster visible for reload-ui; abort cleans up triggers.
    fbEnabled.value = false;
    viewActions.value = [];
    viewTabs.value = null;
    assert.equal(reloadBtn.hidden, false);
    assert.equal(right.children.length, 2);
    assert.equal(right.hidden, false);
    assert.equal(bar.children.length, 4);

    // Leaf & depth-1 root-action breadcrumb unread badge updates in place (preserveDom, 99+ cap, hidden at 0).
    const crumbList = bar.children[1]!.children[0]!;
    const setCrumbs = (next: readonly import('../topbar.ts').BreadcrumbSegment[]): void => {
      (breadcrumbs as unknown as { value: readonly import('../topbar.ts').BreadcrumbSegment[] }).value = next;
    };
    const rootAct = { onActivate: () => {}, hasPopup: 'dialog' as const, expanded: false, indicator: false, indicatorCount: 0 };
    setCrumbs([{ label: 'Chat', action: rootAct }, { label: 'main', badge: 1 }]);
    const leafLi = crumbList.children[1]!;
    const leafCur = leafLi.children[0]!;
    const leafBadge = leafLi.children[1]!;
    assert.equal(leafCur.textContent, 'main');
    assert.equal(leafBadge.tagName, 'IMP-BADGE');
    assert.equal(leafBadge.dataset['part'], 'breadcrumb-badge');
    assert.equal((leafBadge as unknown as { tone: string; variant: string }).tone, 'accent');
    assert.equal((leafBadge as unknown as { tone: string; variant: string }).variant, 'soft');
    assert.equal(leafBadge.textContent, '1');
    assert.equal(leafBadge.getAttribute('aria-label'), '1 unread');
    assert.equal(leafBadge.hidden, false);
    setCrumbs([{ label: 'Chat', action: rootAct }, { label: 'main', badge: 120 }]);
    assert.equal(crumbList.children[1], leafLi, 'leaf li preserved on badge update');
    assert.equal(leafLi.children[1], leafBadge, 'badge node preserved on badge update');
    assert.equal(leafBadge.textContent, '99+');
    assert.equal(leafBadge.getAttribute('aria-label'), '120 unread');
    // Distinct @mention + remaining unread badges on leaf, depth-1 root, and other-channel indicator (task-197).
    setCrumbs([
      { label: 'Chat', action: { ...rootAct, indicator: true, indicatorCount: 3 } },
      { label: 'main', badge: 5, mentionBadge: 2 },
    ]);
    const assertIconPill = (pill: FakeEl, icon: string, count: string, msg?: string): void => {
      assert.equal(pill.children.length, 2, msg ?? `${icon} pill uses [icon, count] anatomy`);
      assert.equal(pill.children[0]!.tagName, 'IMP-ICON', msg);
      assert.equal(pill.children[0]!.getAttribute('name'), icon, msg);
      assert.equal(pill.children[0]!.getAttribute('size'), '12', msg);
      assert.equal(pill.children[0]!.getAttribute('aria-hidden'), 'true', msg);
      assert.equal(pill.children[1]!.tagName, 'SPAN', msg);
      assert.equal(pill.children[1]!.textContent, count, msg);
    };
    const leafMention = leafLi.children[1]!;
    assert.equal(leafMention.dataset['part'], 'breadcrumb-mention-badge');
    assert.equal((leafMention as unknown as { tone: string; variant: string }).tone, 'warn');
    assert.equal((leafMention as unknown as { tone: string; variant: string }).variant, 'solid');
    assertIconPill(leafMention, 'at-sign', '2');
    const leafMentionIcon = leafMention.children[0]!;
    const leafMentionCount = leafMention.children[1]!;
    assert.equal(leafMention.getAttribute('aria-label'), '2 unread mentions');
    assert.equal(leafLi.children[2], leafBadge, 'unread badge DOM node preserved after mention badge');
    assert.equal(leafBadge.children.length, 0, 'generic badge without badgeIcon stays plain numeric');
    assert.equal(leafBadge.textContent, '3');
    assert.equal(leafBadge.getAttribute('aria-label'), '3 other unread');
    const rootBtn = crumbList.children[0]!.children[0]!;
    const rootDot = rootBtn.children[1]!;
    assert.equal(rootDot.hidden, false);
    assert.equal(rootDot.textContent, '');
    assert.equal(rootDot.getAttribute('data-kind'), 'unread');
    assert.equal(rootBtn.getAttribute('data-has-mention-indicator'), null);
    setCrumbs([
      { label: 'Chat', action: { ...rootAct, indicator: true, indicatorCount: 3, indicatorMentions: 1 } },
      { label: 'main', badge: 2, mentionBadge: 2 },
    ]);
    assert.equal(leafLi.children[1], leafMention, 'mention badge DOM node preserved');
    assert.equal(leafMention.children[0], leafMentionIcon, 'mention icon DOM preserved');
    assert.equal(leafMention.children[1], leafMentionCount, 'mention count span DOM preserved');
    assertIconPill(leafMention, 'at-sign', '2');
    assert.equal(leafBadge.hidden, true, 'mention-only hides redundant unread pill');
    assert.equal(rootDot.textContent, '@');
    assert.equal(rootDot.getAttribute('data-kind'), 'mention');
    assert.equal(rootBtn.getAttribute('data-indicator-mentions'), '1');
    assert.notEqual(rootBtn.getAttribute('data-has-mention-indicator'), null);
    // Standalone thread mentionBadge (when badge is omitted) renders at-sign + M without clamping to 0.
    setCrumbs([{ label: 'Chat', action: rootAct }, { label: 'main', mentionBadge: 1 }]);
    assert.equal(leafMention.hidden, false);
    assertIconPill(leafMention, 'at-sign', '1');
    assert.equal(leafMention.getAttribute('aria-label'), '1 unread mention');
    assert.equal(leafBadge.hidden, true);
    assert.equal(rootDot.hidden, true);
    assert.equal(rootDot.textContent, '');
    assert.equal(rootDot.getAttribute('data-kind'), null);
    assert.equal(rootBtn.getAttribute('data-has-mention-indicator'), null);
    assert.equal(rootBtn.getAttribute('data-indicator-mentions'), null);
    setCrumbs([{ label: 'Chat', action: rootAct }, { label: 'main' }]);
    assert.equal(leafMention.hidden, true);
    assert.equal(leafMention.children[0], leafMentionIcon, 'hiding mention badge preserves at-sign icon child');
    assert.equal(leafMentionCount.textContent, '');
    assert.equal(leafMention.getAttribute('aria-label'), null);
    assert.equal(leafBadge.hidden, true);
    assert.equal(leafBadge.textContent, '');
    assert.equal(leafBadge.getAttribute('aria-label'), null);
    setCrumbs([{ label: 'Chat', action: { ...rootAct, badgeCount: 2 } }]);
    const rootLi = crumbList.children[0]!;
    const rootBadge = rootLi.children.find((c) => c.dataset['part'] === 'breadcrumb-badge')!;
    assert.equal(rootBadge.textContent, '2');
    assert.equal(rootBadge.hidden, false);
    setCrumbs([{ label: 'Chat', action: { ...rootAct, badgeCount: 2, mentionBadgeCount: 1 } }]);
    const rootMention = rootLi.children.find((c) => c.dataset['part'] === 'breadcrumb-mention-badge')!;
    assertIconPill(rootMention, 'at-sign', '1');
    assert.equal(rootBadge.textContent, '1');
    assert.equal(rootBadge.getAttribute('aria-label'), '1 other unread');
    setCrumbs([{ label: 'Chat', action: rootAct }, { label: 'main' }]);
    assert.equal(rootBadge.hidden, true, 'root badge hides when expanding back to depth 2');
    assert.equal(rootMention.hidden, true, 'root mention badge hides when expanding back to depth 2');

    // Interactive leaf breadcrumb toggle updates aria-pressed/title/callback in place (preserveDom) and stays leaf-only (task-233).
    const leafCalls: string[] = [];
    const mkLeafAct = (pressed: boolean, tag: string) => ({
      onActivate: () => { leafCalls.push(tag); },
      pressed,
      ariaLabel: 'main, filter unread',
      title: pressed ? 'main · Unread filter on' : 'main · Filter unread',
      focusKey: 'swarm-channel-unread',
    });
    setCrumbs([{ label: 'Chat', action: rootAct }, { label: 'main', badge: 2, action: mkLeafAct(false, 'first') }]);
    const toggleLi = crumbList.children[1]!;
    const toggleBtn = toggleLi.children[0]!;
    const toggleBadge = toggleLi.children[1]!;
    assert.equal(toggleBtn.tagName, 'BUTTON');
    assert.equal(toggleBtn.type, 'button');
    assert.equal(toggleBtn.dataset['part'], 'breadcrumb-current');
    assert.equal(toggleBtn.getAttribute('aria-current'), 'page');
    assert.equal(toggleBtn.getAttribute('aria-pressed'), 'false');
    assert.equal(toggleBtn.getAttribute('aria-label'), 'main, filter unread');
    assert.equal(toggleBtn.getAttribute('data-focus-key'), 'swarm-channel-unread');
    assert.equal(toggleBtn.title, 'main · Filter unread');
    assert.equal(toggleBtn.textContent, 'main');
    toggleBtn.fireClick();
    setCrumbs([{ label: 'Chat', action: rootAct }, { label: 'main', badge: 3, action: mkLeafAct(true, 'second') }]);
    assert.equal(crumbList.children[1], toggleLi, 'leaf li preserved across pressed toggle');
    assert.equal(toggleLi.children[0], toggleBtn, 'leaf button preserved across pressed toggle (keeps focus)');
    assert.equal(toggleLi.children[1], toggleBadge, 'leaf badge preserved across pressed toggle');
    assert.equal(toggleBtn.getAttribute('aria-pressed'), 'true');
    assert.equal(toggleBtn.title, 'main · Unread filter on');
    assert.equal(toggleBadge.textContent, '3');
    toggleBtn.fireClick();
    assert.deepEqual(leafCalls, ['first', 'second']);
    // Non-interactive thread leaf and plain view leaf remain <span>; ancestor stays navigation button.
    let ancestorClicks = 0;
    setCrumbs([
      { label: 'Chat', action: rootAct },
      { label: 'main', onActivate: () => { ancestorClicks++; } },
      { label: 'Thread A' },
    ]);
    assert.equal(crumbList.children[1]!.children[0]!.dataset['part'], 'breadcrumb-ancestor');
    assert.equal(crumbList.children[1]!.children[0]!.getAttribute('aria-pressed'), null);
    crumbList.children[1]!.children[0]!.fireClick();
    assert.equal(ancestorClicks, 1);
    assert.deepEqual(leafCalls, ['first', 'second']);
    assert.equal(crumbList.children[2]!.children[0]!.tagName, 'SPAN');
    // Also works without a root action, and reverts to <span> when cleared.
    setCrumbs([{ label: 'Chat', onActivate: () => {} }, { label: 'imp::flywheel', action: mkLeafAct(true, 'plain-root') }]);
    const plainRootLeaf = crumbList.children[1]!.children[0]!;
    assert.equal(plainRootLeaf.tagName, 'BUTTON');
    assert.equal(plainRootLeaf.getAttribute('aria-pressed'), 'true');
    plainRootLeaf.fireClick();
    assert.deepEqual(leafCalls, ['first', 'second', 'plain-root']);
    setCrumbs([{ label: 'Settings' }]);
    assert.equal(crumbList.children[0]!.children[0]!.tagName, 'SPAN');

    // Interactive @mention & unread breadcrumb badge toggle buttons: leaf + depth-1 root, preserveDom,
    // zero-count persistence while pressed, focus recovery on hide, and passive revert (task-305).
    const badgeCalls: string[] = [];
    const mkBadgeAct = (pressed: boolean, tag: string, ariaLabel: string) => ({
      onActivate: () => { badgeCalls.push(tag); },
      pressed,
      ariaLabel,
      title: `${ariaLabel} title`,
      focusKey: `fk-${tag.split(':')[0]}`,
      filterKey: `k-${tag.split(':')[0]}`,
    });
    const drawerRoot = { ...rootAct, onActivate: () => { badgeCalls.push('drawer'); } };
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        badge: 5,
        mentionBadge: 2,
        action: {
          ...mkLeafAct(false, 'leaf'),
          mentionBadgeAction: mkBadgeAct(false, 'm:1', '2 unread mentions, filter mentions'),
          badgeAction: mkBadgeAct(false, 'u:1', '3 other unread (5 total), filter unread'),
        },
      },
    ]);
    const bLeafLi = crumbList.children[1]!;
    const bLeafBtn = bLeafLi.children[0]!;
    const bMentBtn = bLeafLi.children.find((c) => c.dataset['part'] === 'breadcrumb-mention-badge')!;
    const bUnBtn = bLeafLi.children.find((c) => c.dataset['part'] === 'breadcrumb-badge')!;
    const bMentPill = bMentBtn.children[0]!;
    const bUnPill = bUnBtn.children[0]!;
    assert.equal(bMentBtn.tagName, 'BUTTON');
    assert.equal(bMentBtn.type, 'button');
    assert.equal(bMentBtn.getAttribute('aria-pressed'), 'false');
    assert.equal(bMentBtn.getAttribute('aria-label'), '2 unread mentions, filter mentions');
    assert.equal(bMentBtn.getAttribute('data-focus-key'), 'fk-m');
    assert.equal(bMentBtn.getAttribute('data-filter-key'), 'k-m');
    assert.equal(bMentPill.tagName, 'IMP-BADGE');
    assert.equal(bMentPill.getAttribute('aria-hidden'), 'true');
    assertIconPill(bMentPill, 'at-sign', '2');
    assert.equal((bMentPill as unknown as { tone: string; variant: string }).variant, 'solid');
    assert.equal(bUnBtn.tagName, 'BUTTON');
    assert.equal(bUnBtn.type, 'button');
    assert.equal(bUnBtn.getAttribute('aria-pressed'), 'false');
    assert.equal(bUnBtn.getAttribute('aria-label'), '3 other unread (5 total), filter unread');
    assert.equal(bUnPill.tagName, 'IMP-BADGE');
    assert.equal(bUnPill.getAttribute('aria-hidden'), 'true');
    assert.equal(bUnPill.textContent, '3');
    assert.equal((bUnPill as unknown as { tone: string; variant: string }).variant, 'soft');
    bMentBtn.fireClick();
    bUnBtn.fireClick();
    // Switch to pressed unread with updated count -> preserves button & inner pill DOM identity, flips pill solid.
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        badge: 4,
        mentionBadge: 1,
        action: {
          ...mkLeafAct(true, 'leaf2'),
          mentionBadgeAction: mkBadgeAct(false, 'm:2', '1 unread mention, filter mentions'),
          badgeAction: mkBadgeAct(true, 'u:2', '3 other unread (4 total), filter unread'),
        },
      },
    ]);
    assert.equal(bLeafLi.children.find((c) => c.dataset['part'] === 'breadcrumb-mention-badge'), bMentBtn);
    assert.equal(bLeafLi.children.find((c) => c.dataset['part'] === 'breadcrumb-badge'), bUnBtn);
    assert.equal(bUnBtn.children[0], bUnPill);
    assert.equal(bUnBtn.getAttribute('aria-pressed'), 'true');
    assert.equal((bUnPill as unknown as { variant: string }).variant, 'solid');
    bUnBtn.fireClick();
    // Count drops to 0 while mentions filter stays active -> @0 stays visible & clickable; unread hides keeping pill child.
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        action: {
          ...mkLeafAct(false, 'leaf3'),
          mentionBadgeAction: mkBadgeAct(true, 'm:0', '0 unread mentions, filter mentions'),
          badgeAction: mkBadgeAct(false, 'u:0', '0 unread, filter unread'),
        },
      },
    ]);
    assert.equal(bMentBtn.hidden, false, 'active mention badge stays visible at 0');
    assert.equal(bMentBtn.getAttribute('aria-pressed'), 'true');
    assertIconPill(bMentPill, 'at-sign', '0');
    assert.equal(bUnBtn.hidden, true);
    assert.equal(bUnBtn.children[0], bUnPill, 'hiding badge button keeps inner imp-badge');
    assert.equal(bUnPill.textContent, '');
    assert.equal(bUnBtn.getAttribute('aria-pressed'), null);
    assert.equal(bUnBtn.getAttribute('data-filter-key'), null);
    assert.equal(bUnBtn.getAttribute('data-filter-merged'), null);
    doc.activeElement = bMentBtn;
    bMentBtn.fireClick();
    // Clearing active @0 pill hides it and restores focus to sibling leaf breadcrumb button.
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        action: {
          ...mkLeafAct(false, 'leaf4'),
          mentionBadgeAction: mkBadgeAct(false, 'm:off', '0 unread mentions, filter mentions'),
          badgeAction: mkBadgeAct(false, 'u:off', '0 unread, filter unread'),
        },
      },
    ]);
    assert.equal(bMentBtn.hidden, true);
    assert.equal(doc.activeElement, bLeafBtn, 'focus moves to sibling leaf button when focused @0 hides');
    // Depth-1 single-channel root upgrades passive badges to sibling buttons (never opening drawer) & hides at depth 2.
    setCrumbs([{
      label: 'Chat',
      action: {
        ...drawerRoot,
        badgeAction: mkBadgeAct(true, 'ru:0', '0 unread, filter unread'),
        mentionBadgeAction: mkBadgeAct(false, 'rm:0', '0 unread mentions, filter mentions'),
      },
    }]);
    const rLi = crumbList.children[0]!;
    const rUnBtn = rLi.children.find((c) => c.dataset['part'] === 'breadcrumb-badge')!;
    assert.equal(rUnBtn.tagName, 'BUTTON');
    assert.equal(rUnBtn.hidden, false, 'depth-1 active unread badge stays visible at 0');
    assert.equal(rUnBtn.children[0]!.textContent, '0');
    assert.equal(rUnBtn.getAttribute('aria-pressed'), 'true');
    rUnBtn.fireClick();
    assert.deepEqual(badgeCalls, ['m:1', 'u:1', 'u:2', 'm:0', 'ru:0'], 'badge clicks never invoke drawer root');
    setCrumbs([
      {
        label: 'Chat',
        action: { ...drawerRoot, badgeAction: mkBadgeAct(true, 'ru:0', '0 unread, filter unread') },
      },
      { label: 'Thread B', mentionBadge: 2 },
    ]);
    assert.equal(rUnBtn.hidden, true, 'depth-1 active badge hides when expanding to depth 2');
    const threadMent = crumbList.children[1]!.children.find((c) => c.dataset['part'] === 'breadcrumb-mention-badge')!;
    assert.equal(threadMent.tagName, 'IMP-BADGE', 'badge without action stays passive imp-badge');
    // Segment-level badgeAction reverts back to passive imp-badge when action is removed.
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      { label: 'Thread B', mentionBadge: 2, mentionBadgeAction: mkBadgeAct(false, 'tm:1', '2 unread mentions, filter') },
    ]);
    assert.equal(crumbList.children[1]!.children.find((c) => c.dataset['part'] === 'breadcrumb-mention-badge')!.tagName, 'BUTTON');
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      { label: 'Thread B', mentionBadge: 2 },
    ]);
    assert.equal(crumbList.children[1]!.children.find((c) => c.dataset['part'] === 'breadcrumb-mention-badge')!.tagName, 'IMP-BADGE');

    // Orthogonal waiting-on breadcrumb badge beside @mention and unread (task-400).
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        waitingBadge: 4,
        action: {
          ...mkLeafAct(false, 'wleaf1'),
          waitingBadgeAction: mkBadgeAct(false, 'w:1', '4 waiting on you, filter waiting on you'),
        },
      },
    ]);
    const wLeafLi = crumbList.children[1]!;
    const wLeafBtn = wLeafLi.children[0]!;
    const wBtn = wLeafLi.children.find((c) => c.dataset['part'] === 'breadcrumb-waiting-badge')!;
    const wPill = wBtn.children[0]!;
    const wIcon = wPill.children[0]!;
    const wCount = wPill.children[1]!;
    assert.equal(wBtn.tagName, 'BUTTON');
    assert.equal(wBtn.hidden, false, 'waiting badge renders when unread is 0');
    assert.equal(wBtn.getAttribute('aria-pressed'), 'false');
    assert.equal(wBtn.getAttribute('aria-label'), '4 waiting on you, filter waiting on you');
    assert.equal(wBtn.getAttribute('data-focus-key'), 'fk-w');
    assert.equal((wPill as unknown as { tone: string; variant: string }).tone, 'warn');
    assert.equal((wPill as unknown as { tone: string; variant: string }).variant, 'soft');
    assert.equal(wIcon.tagName, 'IMP-ICON');
    assert.equal(wIcon.getAttribute('name'), 'hourglass');
    assert.equal(wCount.textContent, '4');
    // Adding @mention and unread later inserts them AFTER waiting ([waiting, mention, unread]) without clamping or subtracting waiting.
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        badge: 3,
        mentionBadge: 1,
        waitingBadge: 105,
        action: {
          ...mkLeafAct(false, 'wleaf2'),
          mentionBadgeAction: mkBadgeAct(false, 'wm:1', '1 unread mention, filter mentions'),
          badgeAction: mkBadgeAct(false, 'wu:1', '2 other unread (3 total), filter unread'),
          waitingBadgeAction: mkBadgeAct(true, 'w:2', '105 waiting on you, filter waiting on you'),
        },
      },
    ]);
    assert.deepEqual(
      wLeafLi.children.slice(1).map((c) => c.dataset['part']),
      ['breadcrumb-waiting-badge', 'breadcrumb-mention-badge', 'breadcrumb-badge'],
    );
    assert.equal(wLeafLi.children[1], wBtn, 'waiting button DOM preserved');
    assertIconPill(wLeafLi.children[2]!.children[0]!, 'at-sign', '1');
    assert.equal(wLeafLi.children[3]!.children[0]!.textContent, '2', 'waiting is never subtracted from unread');
    assert.equal(wPill.children[0], wIcon, 'hourglass icon DOM preserved');
    assert.equal(wPill.children[1], wCount, 'count span DOM preserved');
    assert.equal(wCount.textContent, '99+');
    assert.equal(wBtn.getAttribute('aria-pressed'), 'true');
    assert.equal((wPill as unknown as { variant: string }).variant, 'solid');
    wBtn.fireClick();
    // Last wait resolves while pressed -> stays visible as 0; unpressing hides, preserves icon, and restores focus.
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        action: {
          ...mkLeafAct(false, 'wleaf3'),
          waitingBadgeAction: mkBadgeAct(true, 'w:0', '0 waiting on you, filter waiting on you'),
        },
      },
    ]);
    assert.equal(wBtn.hidden, false);
    assert.equal(wBtn.getAttribute('aria-pressed'), 'true');
    assert.equal(wCount.textContent, '0');
    doc.activeElement = wBtn;
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        action: {
          ...mkLeafAct(false, 'wleaf4'),
          waitingBadgeAction: mkBadgeAct(false, 'w:off', '0 waiting on you, filter waiting on you'),
        },
      },
    ]);
    assert.equal(wBtn.hidden, true);
    assert.equal(wBtn.getAttribute('aria-pressed'), null);
    assert.equal(wPill.children[0], wIcon, 'hiding waiting badge keeps hourglass icon child');
    assert.equal(wCount.textContent, '');
    assert.equal(doc.activeElement, wLeafBtn, 'focus returns to leaf button when focused waiting 0 hides');
    // Solo-channel depth-1 root shows waitingBadgeCount without badgeCount and hides at depth 2.
    setCrumbs([{
      label: 'Chat',
      action: {
        ...drawerRoot,
        waitingBadgeCount: 2,
        waitingBadgeAction: mkBadgeAct(false, 'rw:1', '2 waiting on you, filter waiting on you'),
      },
    }]);
    const rWaitBtn = crumbList.children[0]!.children.find((c) => c.dataset['part'] === 'breadcrumb-waiting-badge')!;
    assert.equal(rWaitBtn.hidden, false);
    assert.equal(rWaitBtn.children[0]!.children[1]!.textContent, '2');
    rWaitBtn.fireClick();
    assert.deepEqual(badgeCalls.slice(-2), ['w:2', 'rw:1']);
    setCrumbs([
      { label: 'Chat', action: { ...drawerRoot, waitingBadgeCount: 2, waitingBadgeAction: mkBadgeAct(true, 'rw:2', '2 waiting') } },
      { label: 'Thread C', waitingBadge: 1 },
    ]);
    assert.equal(rWaitBtn.hidden, true, 'depth-1 waiting badge hides when expanding to depth 2');
    const passiveWait = crumbList.children[1]!.children.find((c) => c.dataset['part'] === 'breadcrumb-waiting-badge')!;
    assert.equal(passiveWait.tagName, 'IMP-BADGE');
    assert.equal(passiveWait.getAttribute('aria-label'), '1 waiting on you');
    assert.equal(passiveWait.children[0]!.getAttribute('name'), 'hourglass');

    // Parallel [icon + count] triad & opt-in badgeIcon (preserveDom, 0-pressed, icon swap, icon->plain, unknown icon, task-fw-c1689fcbe69ab2ea).
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        badge: 5,
        badgeIcon: 'mail',
        mentionBadge: 2,
        waitingBadge: 3,
        action: {
          ...mkLeafAct(false, 'p1'),
          badgeIcon: 'mail',
          mentionBadgeAction: mkBadgeAct(false, 'pm:1', '2 unread mentions, filter mentions'),
          badgeAction: mkBadgeAct(false, 'pu:1', '3 other unread (5 total), filter unread'),
          waitingBadgeAction: mkBadgeAct(false, 'pw:1', '3 waiting on you, filter waiting on you'),
        },
      },
    ]);
    const pLi = crumbList.children[1]!;
    const pMentBtn = pLi.children.find((c) => c.dataset['part'] === 'breadcrumb-mention-badge')!;
    const pUnBtn = pLi.children.find((c) => c.dataset['part'] === 'breadcrumb-badge')!;
    const pWaitBtn = pLi.children.find((c) => c.dataset['part'] === 'breadcrumb-waiting-badge')!;
    assertIconPill(pMentBtn.children[0]!, 'at-sign', '2');
    assertIconPill(pUnBtn.children[0]!, 'mail', '3');
    assertIconPill(pWaitBtn.children[0]!, 'hourglass', '3');
    const pUnPill = pUnBtn.children[0]!;
    const pUnIcon = pUnPill.children[0]!;
    const pUnCount = pUnPill.children[1]!;
    // Count drop to 0 while pressed retains mail icon via action.badgeIcon with identical DOM nodes.
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        action: {
          ...mkLeafAct(true, 'p2'),
          badgeIcon: 'mail',
          badgeAction: mkBadgeAct(true, 'pu:0', '0 unread, filter unread'),
        },
      },
    ]);
    assert.equal(pUnBtn.hidden, false);
    assert.equal(pUnBtn.children[0], pUnPill);
    assert.equal(pUnPill.children[0], pUnIcon, 'unread icon DOM preserved at pressed 0');
    assert.equal(pUnPill.children[1], pUnCount, 'unread count span DOM preserved at pressed 0');
    assertIconPill(pUnPill, 'mail', '0');
    // Hiding keeps icon child; swapping badgeIcon updates name in place; clearing/unknown icon strips children even at equal count.
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        action: {
          ...mkLeafAct(false, 'p3'),
          badgeIcon: 'mail',
          badgeAction: mkBadgeAct(false, 'pu:off', '0 unread, filter unread'),
        },
      },
    ]);
    assert.equal(pUnBtn.hidden, true);
    assert.equal(pUnPill.children[0], pUnIcon);
    assert.equal(pUnCount.textContent, '');
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        badge: 3,
        badgeIcon: 'inbox',
        action: {
          ...mkLeafAct(false, 'p4'),
          badgeIcon: 'mail',
          badgeAction: mkBadgeAct(false, 'pu:3', '3 unread, filter unread'),
        },
      },
    ]);
    assert.equal(pUnPill.children[0], pUnIcon, 'segment badgeIcon overrides action.badgeIcon in place');
    assertIconPill(pUnPill, 'inbox', '3');
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        badge: 3,
        action: {
          ...mkLeafAct(false, 'p5'),
          badgeAction: mkBadgeAct(false, 'pu:plain', '3 items'),
        },
      },
    ]);
    assert.equal(pUnPill.children.length, 0, 'omitting badgeIcon strips stale icon children at unchanged count');
    assert.equal(pUnPill.textContent, '3');
    setCrumbs([
      { label: 'Chat', action: drawerRoot },
      {
        label: 'main',
        badge: 4,
        badgeIcon: 'not-a-real-icon',
        action: {
          ...mkLeafAct(false, 'p6'),
          badgeAction: mkBadgeAct(false, 'pu:bad', '4 items'),
        },
      },
    ]);
    assert.equal(pUnPill.children.length, 0, 'unknown badgeIcon falls back to plain numeric without missing glyph');
    assert.equal(pUnPill.textContent, '4');
    // Depth-1 solo root honors rootAction.badgeIcon (and rootSeg.badgeIcon fallback); plain-root leaf honors badgeIcon opt-in.
    setCrumbs([{
      label: 'Chat',
      action: {
        ...drawerRoot,
        badgeIcon: 'mail',
        badgeAction: mkBadgeAct(true, 'pru:0', '0 unread, filter unread'),
      },
    }]);
    const prUnBtn = crumbList.children[0]!.children.find((c) => c.dataset['part'] === 'breadcrumb-badge')!;
    assertIconPill(prUnBtn.children[0]!, 'mail', '0');
    setCrumbs([{ label: 'Chat', badge: 2, badgeIcon: 'inbox', action: drawerRoot }]);
    const prPassive = crumbList.children[0]!.children.find((c) => c.dataset['part'] === 'breadcrumb-badge')!;
    assert.equal(prPassive.tagName, 'IMP-BADGE');
    assertIconPill(prPassive, 'inbox', '2');
    setCrumbs([{ label: 'Items', onActivate: () => {} }, { label: 'Open', badge: 6, badgeIcon: 'mail' }]);
    const plainIconBadge = crumbList.children[1]!.children.find((c) => c.dataset['part'] === 'breadcrumb-badge')!;
    assertIconPill(plainIconBadge, 'mail', '6');
    setCrumbs([{ label: 'Items', onActivate: () => {} }, { label: 'Open', badge: 6 }]);
    assert.equal(plainIconBadge.children.length, 0, 'plain-root badge reverts to plain numeric without badgeIcon');
    assert.equal(plainIconBadge.textContent, '6');
    // Reverse arrival order (unread -> mention -> waiting) still yields [waiting, mention, unread] with preserveDom.
    setCrumbs([{ label: 'Items', onActivate: () => {} }, { label: 'Rev', badge: 2, badgeIcon: 'mail' }]);
    const revLi = crumbList.children[1]!;
    const revU = revLi.children[1]!;
    setCrumbs([{ label: 'Items', onActivate: () => {} }, { label: 'Rev', badge: 3, mentionBadge: 1, badgeIcon: 'mail' }]);
    const revM = revLi.children[1]!;
    setCrumbs([{ label: 'Items', onActivate: () => {} }, { label: 'Rev', badge: 3, mentionBadge: 1, waitingBadge: 2, badgeIcon: 'mail' }]);
    assert.deepEqual(
      revLi.children.slice(1).map((c) => c.dataset['part']),
      ['breadcrumb-waiting-badge', 'breadcrumb-mention-badge', 'breadcrumb-badge'],
    );
    assertIconPill(revLi.children[1]!, 'hourglass', '2');
    assert.equal(revLi.children[2], revM, 'mention badge preserved when waiting prepended');
    assert.equal(revLi.children[3], revU, 'unread badge preserved when waiting prepended');
    ac.abort();

    // Sync chip compact-icon review mode + hideReview (mobile thread view) semantics.
    const syncRoot = doc.createElement('div');
    const syncAc = new AbortController();
    const mkSync = (over: Record<string, unknown> = {}) => ({
      phase: 'live',
      lastSeq: 1,
      pendingCount: 0,
      visiblePendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
      failedCount: 0,
      authRequired: false,
      uiUpdateAvailable: false,
      lastSyncedAt: null,
      storageDegraded: false,
      ...over,
    });
    const syncSig = signal(mkSync({ conflictCount: 2, failedCount: 4 }));
    const hideReview = signal(false);
    wb.mountWorkbenchTopbar(syncRoot as unknown as HTMLElement, {
      view: signal('chat'),
      breadcrumbs: signal([{ label: 'Chat' }, { label: 'main' }]),
      viewActions: signal([{ id: 'search', icon: 'search', ariaLabel: 'Search', onActivate: () => {} }]),
      slots: signal([]),
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true }) } as unknown as Dispatcher,
      signal: syncAc.signal,
      sync: {
        state: {
          sync: syncSig,
          outbox: signal([]),
          retryNow: () => {},
        } as unknown as Parameters<typeof wb.mountWorkbenchTopbar>[1]['sync'] extends infer S
          ? S extends { state: infer T } ? T : never
          : never,
        hideReview,
      },
    });
    const sBar = syncRoot.children[0]!;
    const sRight = sBar.children[2]!;
    const findChip = () => sRight.children.find((c) => c.dataset['part'] === 'sync-chip') ?? null;
    const chip0 = findChip()!;
    assert.ok(chip0, 'review chip mounted when hideReview=false');
    assert.equal(sBar.dataset['hasSync'], 'true');
    assert.equal(sBar.dataset['syncCompactIcon'], 'true');
    assert.equal(chip0.dataset['kind'], 'review');
    assert.equal(chip0.dataset['compactIcon'], 'true');
    assert.equal(chip0.children[1]!.textContent, '6 need review');
    assert.equal(chip0.children[2]!.textContent, '');
    assert.equal(chip0.children[3]!.hidden, false);
    assert.equal(chip0.children[3]!.textContent, '6');
    assert.equal(chip0.nextSibling?.dataset['part'], 'view-actions');

    // Review-only (even with quiet-only pendingCount > 0, visiblePendingCount === 0) hides when hideReview=true.
    hideReview.value = true;
    assert.equal(findChip(), null);
    assert.equal(chip0.hidden, true);
    assert.equal(sBar.dataset['hasSync'], undefined);
    assert.equal(sBar.dataset['syncCompactIcon'], undefined);
    syncSig.value = mkSync({ conflictCount: 2, failedCount: 4, pendingCount: 3, visiblePendingCount: 0 });
    assert.equal(findChip(), null, 'quiet-only pendingCount stays hidden when hideReview=true');

    // Review + visiblePendingCount > 0 falls through to N pending; offline & reconnecting remain visible.
    syncSig.value = mkSync({ conflictCount: 2, failedCount: 4, pendingCount: 5, visiblePendingCount: 2 });
    const syncingChip = findChip()!;
    assert.equal(syncingChip, chip0, 'reuses same sync button instance');
    assert.equal(syncingChip.dataset['kind'], 'syncing');
    assert.equal(syncingChip.dataset['compactIcon'], undefined);
    assert.equal(sBar.dataset['syncCompactIcon'], undefined);
    assert.equal(syncingChip.children[1]!.textContent, '2 pending');
    assert.equal(syncingChip.children[3]!.hidden, true);

    syncSig.value = mkSync({ phase: 'offline', conflictCount: 2, visiblePendingCount: 1 });
    assert.equal(findChip()?.dataset['kind'], 'offline');
    assert.equal(findChip()?.dataset['compactIcon'], undefined);
    syncSig.value = mkSync({ phase: 'reconnecting', conflictCount: 2 });
    assert.equal(findChip()?.dataset['kind'], 'reconnecting');
    assert.equal(findChip()?.dataset['compactIcon'], undefined);

    // Returning from thread view re-inserts the same button before view-actions with 99+ cap.
    syncSig.value = mkSync({ conflictCount: 120 });
    assert.equal(findChip(), null);
    hideReview.value = false;
    assert.equal(findChip(), chip0);
    assert.equal(chip0.hidden, false);
    assert.equal(chip0.dataset['kind'], 'review');
    assert.equal(chip0.dataset['compactIcon'], 'true');
    assert.equal(chip0.children[3]!.textContent, '99+');
    assert.equal(chip0.nextSibling?.dataset['part'], 'view-actions');

    // Open Sync & Queue popover stays anchored with raw review view (not "Synced") until closed.
    chip0.fireClick();
    assert.equal(chip0.getAttribute('aria-expanded'), 'true');
    hideReview.value = true;
    assert.equal(findChip(), chip0);
    assert.equal(chip0.dataset['kind'], 'review');
    assert.equal(chip0.children[1]!.textContent, '120 need review');
    assert.equal(chip0.dataset['compactIcon'], 'true');
    chip0.fireClick();
    assert.equal(findChip(), null);
    assert.equal(sBar.dataset['hasSync'], undefined);
    assert.equal(sBar.dataset['syncCompactIcon'], undefined);
    syncAc.abort();
  });

  it('20. renders shared upper-right Chat unread count badge (0-hide, 99+ cap, preserveDom, aria-label) (task-29)', async () => {
    const { computed, signal } = await import('@imp/core/reactive');
    assert.equal(wb.WORKBENCH_VIEW_UNREAD_EVENT, 'imp-workbench-view-unread');
    assert.equal(wb.WORKBENCH_MARK_READ_EVENT, 'imp-workbench-mark-read');
    assert.equal(wb.formatNavBadgeCount(0), '');
    assert.equal(wb.formatNavBadgeCount(-3), '');
    assert.equal(wb.formatNavBadgeCount(Number.NaN), '');
    assert.equal(wb.formatNavBadgeCount(0.9), '');
    assert.equal(wb.formatNavBadgeCount(1), '1');
    assert.equal(wb.formatNavBadgeCount(99), '99');
    assert.equal(wb.formatNavBadgeCount(100), '99+');
    assert.equal(wb.parseWorkbenchViewUnreadCount(null), null);
    assert.equal(wb.parseWorkbenchViewUnreadCount(undefined), null);
    assert.equal(wb.parseWorkbenchViewUnreadCount(4.8), 4);
    assert.equal(wb.parseWorkbenchViewUnreadCount(-1), undefined);
    assert.equal(wb.parseWorkbenchViewUnreadCount(Number.POSITIVE_INFINITY), undefined);
    assert.equal(wb.parseWorkbenchViewUnreadCount('3'), undefined);
    // Unread/mention tracking is owned by packages/swarm (tested in swarm_ui.test.ts) since the
    // dynamic [[ui.pages]] cutover; the shell consumes `imp-workbench-view-unread` counts only.

    // Bottombar DOM contract across mobile bottom row (<600px) and desktop rail (>=600px).
    type Listener = (ev: unknown) => void;
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly listeners = new Map<string, Set<Listener>>();
      children: FakeEl[] = [];
      parentNode: FakeEl | null = null;
      className = '';
      id = '';
      type = '';
      name = '';
      size = '';
      variant = '';
      tone = '';
      textContent = '';
      hidden = false;
      disabled = false;
      inert = false;
      tabIndex = 0;
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      get firstChild(): FakeEl | null { return this.children[0] ?? null; }
      get nextSibling(): FakeEl | null {
        if (!this.parentNode) return null;
        const idx = this.parentNode.children.indexOf(this);
        return idx >= 0 ? (this.parentNode.children[idx + 1] ?? null) : null;
      }
      get isConnected(): boolean { return this.parentNode !== null; }
      append(...nodes: FakeEl[]): void {
        for (const n of nodes) {
          if (n.parentNode) n.remove();
          n.parentNode = this;
          this.children.push(n);
        }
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
      readonly defaultView = {
        innerWidth: 1440,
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

    const doc = new FakeDoc();
    const root = doc.createElement('div');
    const rail = doc.createElement('div');
    const view = signal('agents');
    const unreadMention = signal(false);
    const unreadCount = signal(0);
    const unreadMentionCount = signal(0);
    const pendingRestartCount = signal(0);
    const keyboardOpen = signal(false);
    const railCollapsed = signal(false);
    const pageChords = signal<ReadonlyMap<string, { readonly chord: string; readonly label: string; readonly aria: string }>>(
      new Map([
        ['chat', { chord: 'Mod+1', label: 'Ctrl+1', aria: 'Control+1' }],
        ['settings', { chord: 'Mod+2', label: 'Ctrl+2', aria: 'Control+2' }],
      ]),
    );
    const ac = new AbortController();

    const pagesSig = signal<readonly wb.WorkbenchPageDescriptor[]>([
      TEST_PAGES.byId.get('chat')!,
      wb.SETTINGS_PAGE_DESCRIPTOR,
    ]);
    const pageUnread = computed<ReadonlyMap<string, wb.WorkbenchPageUnreadState>>(() =>
      new Map([
        [
          'chat',
          {
            count: unreadCount.value,
            mentions: unreadMentionCount.value,
            mentionPip: unreadMention.value,
          },
        ],
      ]),
    );
    const mounted = wb.mountWorkbenchBottombar(root as unknown as HTMLElement, {
      view,
      pages: pagesSig,
      pageUnread,
      pageChords,
      railCollapsed,
      pendingRestartCount,
      keyboardOpen,
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as unknown as Parameters<typeof wb.mountWorkbenchBottombar>[1]['dispatcher'],
      signal: ac.signal,
      railRoot: rail as unknown as HTMLElement,
    });

    const chatBtn = (mounted.navElement as unknown as FakeEl).children.find((c) => c.dataset['slotId'] === 'chat')!;
    const wrap = chatBtn.children[0]!;
    const pip = chatBtn.children[1]!;
    const badge = wrap.children[1]!;
    assert.equal(wrap.className, 'imp-wb-icon-wrap');
    assert.equal(badge.tagName, 'IMP-BADGE');
    assert.equal(badge.variant, 'solid');
    assert.equal(badge.tone, 'accent');
    assert.equal(badge.size, 'sm');
    assert.equal(badge.dataset['corner'], 'top-end');
    assert.equal(badge.dataset['part'], 'count');
    assert.equal(badge.dataset['kind'], undefined);
    assert.equal(badge.getAttribute('aria-hidden'), 'true');
    assert.equal(badge.hidden, true);
    assert.equal(badge.textContent, '');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat');
    assert.equal((mounted.navElement as unknown as FakeEl).parentNode, rail, 'desktop >=600px hosts unified nav in rail');

    unreadMention.value = true;
    assert.equal(pip.hidden, false);
    assert.equal(pip.dataset['tone'], 'warn');
    assert.equal(pip.dataset['glyph'], 'diamond');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat \u00b7 unread mention');
    unreadCount.value = 1;
    assert.equal(badge.hidden, false);
    assert.equal(badge.textContent, '1');
    assert.equal(badge.tone, 'accent');
    assert.equal(badge.variant, 'soft');
    assert.equal(badge.dataset['kind'], 'unread');
    assert.equal(pip.hidden, true, 'mention pip stays hidden when numeric unread badge is shown');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat \u00b7 1 unread message');
    assert.equal(wrap.children[1], badge, 'badge DOM node preserved in place');

    // Direct mentions upgrade the same badge node to high-signal warn solid plain numeric attention badge with distinct aria-label.
    unreadMentionCount.value = 1;
    assert.equal(badge.textContent, '1');
    assert.equal(badge.tone, 'warn');
    assert.equal(badge.variant, 'solid');
    assert.equal(badge.dataset['kind'], 'attention');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat \u00b7 1 unread mention');
    unreadCount.value = 4;
    assert.equal(badge.textContent, '1');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat \u00b7 1 unread mention, 3 other unread messages');
    unreadCount.value = 142;
    unreadMentionCount.value = 120;
    assert.equal(badge.textContent, '99+');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat \u00b7 120 unread mentions, 22 other unread messages');
    unreadMentionCount.value = 0;

    // Remains visible while on Chat if scrolled up (unreadCount > 0), and caps at 99+.
    view.value = 'chat';
    unreadCount.value = 142;
    assert.equal(badge.hidden, false);
    assert.equal(badge.textContent, '99+');
    assert.equal(badge.tone, 'accent');
    assert.equal(badge.variant, 'soft');
    assert.equal(badge.dataset['kind'], 'unread');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat \u00b7 142 unread messages');

    // Resize to mobile bottom bar preserves the exact same badge node & position contract.
    doc.defaultView.innerWidth = 443;
    for (const fn of doc.defaultView.listeners.get('resize') ?? []) fn({});
    assert.equal((mounted.navElement as unknown as FakeEl).parentNode, mounted.element as unknown as FakeEl);
    assert.equal(wrap.children[1], badge);

    unreadCount.value = 0;
    assert.equal(badge.hidden, true);
    assert.equal(badge.textContent, '');
    assert.equal(badge.dataset['kind'], undefined);
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat');

    // Combined mentions + waiting attention badge (task-806): all (M, W, U) combinations, sum-before-cap,
    // clamping, transitions, active-view persistence, preserveDom, and L1 seededBadges migration.
    const secondary = wrap.children[2]!;
    assert.equal(secondary.tagName, 'IMP-BADGE');
    assert.equal(secondary.dataset['corner'], 'bottom-end');
    assert.equal(secondary.dataset['part'], 'secondary-count');
    assert.equal(secondary.hidden, true);

    const wCount = signal(0);
    const mCount = signal(0);
    const uCount = signal(0);
    const mPip = signal(false);
    const cacheKv = new Map<string, string>();
    const cacheStorage = {
      getItem: (k: string) => cacheKv.get(k) ?? null,
      setItem: (k: string, v: string) => { cacheKv.set(k, v); },
      removeItem: (k: string) => { cacheKv.delete(k); },
    } as unknown as Storage;
    const attSettled = signal(true);
    const attAc = new AbortController();
    const attView = signal('tasks');
    const attMounted = wb.mountWorkbenchBottombar(doc.createElement('div') as unknown as HTMLElement, {
      view: attView,
      pages: signal([TEST_PAGES.byId.get('chat')!, wb.SETTINGS_PAGE_DESCRIPTOR]),
      pageUnread: computed(() => new Map([['chat', { count: uCount.value, mentions: mCount.value, waiting: wCount.value, mentionPip: mPip.value }]])),
      pendingRestartCount: signal(0),
      keyboardOpen: signal(false),
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as never,
      signal: attAc.signal,
      badgeCache: { storage: cacheStorage, key: 'imp-ui-v2:badges:att', settled: attSettled },
    });
    const attNavKids = (attMounted.navElement as unknown as FakeEl).children;
    const dBtn = attNavKids.find((c) => c.dataset['slotId'] === 'chat')!;
    const dTip = attNavKids.find((c) => c.tagName === 'IMP-TOOLTIP' && c.getAttribute('anchor') === dBtn.id)!;
    const dWrap = dBtn.children[0]!;
    const dPip = dBtn.children[1]!;
    const dPri = dWrap.children[1]!;
    const dSec = dWrap.children[2]!;

    // (0, 2, 3): waiting-only renders on top-end as warn solid attention, suppresses plain unread, keeps secondary hidden.
    uCount.value = 3;
    wCount.value = 2;
    assert.equal(dPri.hidden, false);
    assert.equal(dPri.textContent, '2');
    assert.equal(dPri.tone, 'warn');
    assert.equal(dPri.variant, 'solid');
    assert.equal(dPri.dataset['kind'], 'attention');
    assert.equal(dSec.hidden, true);
    assert.equal(dWrap.dataset['dualBadge'], undefined);
    assert.equal(dBtn.getAttribute('aria-label'), 'Chat \u00b7 2 waiting on you, 3 unread messages');
    assert.equal(dTip.getAttribute('text'), 'Chat \u00b7 2 waiting on you, 3 unread messages');

    // (4, 6, 7): mentions + waiting sum into one combined plain numeric badge with exact aria breakdown.
    mCount.value = 4;
    wCount.value = 6;
    uCount.value = 7;
    assert.equal(dPri.hidden, false);
    assert.equal(dPri.textContent, '10');
    assert.equal(dPri.tone, 'warn');
    assert.equal(dPri.variant, 'solid');
    assert.equal(dPri.dataset['kind'], 'attention');
    assert.equal(dSec.hidden, true);
    assert.equal(dWrap.dataset['dualBadge'], undefined);
    assert.equal(dBtn.getAttribute('aria-label'), 'Chat \u00b7 4 unread mentions, 6 waiting on you, 3 other unread messages');

    // Sum-before-cap boundary: (50, 49, 50) -> '99'; (60, 50, 60) -> '99+' (each < 99, sum > 99).
    mCount.value = 50;
    wCount.value = 49;
    uCount.value = 50;
    assert.equal(dPri.textContent, '99');
    assert.equal(dSec.hidden, true);
    mCount.value = 60;
    wCount.value = 50;
    uCount.value = 60;
    assert.equal(dPri.textContent, '99+');
    assert.equal(dPri.dataset['kind'], 'attention');
    assert.equal(dSec.hidden, true);
    assert.equal(dWrap.dataset['dualBadge'], undefined);
    assert.equal(dBtn.getAttribute('aria-label'), 'Chat \u00b7 60 unread mentions, 50 waiting on you');

    // Clamping: (5, 3, 2) -> mentions clamped to 2, waiting unclamped 3 -> '5'.
    mCount.value = 5;
    wCount.value = 3;
    uCount.value = 2;
    assert.equal(dPri.textContent, '5');
    assert.equal(dPri.dataset['kind'], 'attention');
    assert.equal(dSec.hidden, true);
    assert.equal(dBtn.getAttribute('aria-label'), 'Chat \u00b7 2 unread mentions, 3 waiting on you');

    // (0, 0, 3) -> plain accent soft unread; (0, 0, 0) + mentionPip off-Chat -> diamond pip, hidden badge.
    mCount.value = 0;
    wCount.value = 0;
    uCount.value = 3;
    assert.equal(dPri.hidden, false);
    assert.equal(dPri.textContent, '3');
    assert.equal(dPri.tone, 'accent');
    assert.equal(dPri.variant, 'soft');
    assert.equal(dPri.dataset['kind'], 'unread');
    assert.equal(dSec.hidden, true);
    uCount.value = 0;
    mPip.value = true;
    assert.equal(dPri.hidden, true);
    assert.equal(dSec.hidden, true);
    assert.equal(dPip.hidden, false);
    assert.equal(dPip.dataset['glyph'], 'diamond');
    assert.equal(dPip.dataset['tone'], 'warn');
    mPip.value = false;

    // Transitions, active-view persistence, and preserveDom.
    mCount.value = 2;
    wCount.value = 4;
    uCount.value = 5;
    assert.equal(dPri.textContent, '6');
    assert.deepEqual(JSON.parse(cacheKv.get('imp-ui-v2:badges:att')!).chat, {
      text: '6', tone: 'warn', variant: 'solid', kind: 'attention',
    });

    // Cold-boot reload restores combined attention badge with no secondary, and clearSeededBadges({ disable: true }) wipes & blocks writes.
    const reloadAc = new AbortController();
    const reloadSettled = signal(false);
    const reloadUnread = signal<ReadonlyMap<string, { count: number; mentions: number; waiting: number }>>(new Map());
    const reloadMounted = wb.mountWorkbenchBottombar(doc.createElement('div') as unknown as HTMLElement, {
      view: signal('tasks'),
      pages: signal([TEST_PAGES.byId.get('chat')!, wb.SETTINGS_PAGE_DESCRIPTOR]),
      pageUnread: reloadUnread,
      pendingRestartCount: signal(0),
      keyboardOpen: signal(false),
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as never,
      signal: reloadAc.signal,
      badgeCache: { storage: cacheStorage, key: 'imp-ui-v2:badges:att', settled: reloadSettled },
    });
    const rWrap = (reloadMounted.navElement as unknown as FakeEl).children.find((c) => c.dataset['slotId'] === 'chat')!.children[0]!;
    assert.equal(rWrap.children[1]!.hidden, false);
    assert.equal(rWrap.children[1]!.textContent, '6');
    assert.equal(rWrap.children[1]!.tone, 'warn');
    assert.equal(rWrap.children[1]!.variant, 'solid');
    assert.equal(rWrap.children[1]!.dataset['kind'], 'attention');
    assert.equal(rWrap.children[2]!.hidden, true);
    assert.equal(rWrap.dataset['dualBadge'], undefined);
    reloadMounted.clearSeededBadges({ disable: true });
    assert.equal(rWrap.children[1]!.hidden, true);
    assert.equal(rWrap.children[2]!.hidden, true);
    assert.equal(rWrap.dataset['dualBadge'], undefined);
    assert.equal(cacheKv.has('imp-ui-v2:badges:att'), false);
    reloadUnread.value = new Map([['chat', { count: 3, mentions: 1, waiting: 2 }]]);
    reloadSettled.value = true;
    assert.equal(cacheKv.has('imp-ui-v2:badges:att'), false, 'disable: true prevents subsequent cache writes');
    reloadAc.abort();

    // Legacy L1 cache migration matrix: readSeededBadges is read-only; waiting/legacy entries drop on frame 0
    // with zero flash and overwrite/remove stale storage on settle even when live counts settle to 0.
    const legacyDropCases: ReadonlyArray<readonly [string, Record<string, unknown>, { count: number; mentions: number; waiting: number } | null]> = [
      ['dual-plain', { text: '7', tone: 'warn', variant: 'solid', kind: 'mention', secondary: { text: '4', tone: 'warn', variant: 'soft', kind: 'waiting' } }, null],
      ['dual-at', { text: '@7', tone: 'warn', variant: 'solid', kind: 'mention', secondary: { text: '4', tone: 'warn', variant: 'soft', kind: 'waiting' } }, { count: 7, mentions: 7, waiting: 4 }],
      ['at-mention', { text: '@7', tone: 'warn', variant: 'solid', kind: 'mention' }, null],
      ['waiting-sec-only', { text: '', tone: 'accent', variant: 'solid', secondary: { text: '4', tone: 'warn', variant: 'soft', kind: 'waiting' } }, null],
      ['waiting-primary', { text: '4', tone: 'warn', variant: 'soft', kind: 'waiting' }, null],
    ];
    for (const [name, legacyEntry, liveAfter] of legacyDropCases) {
      const legKey = `imp-ui-v2:badges:legacy:${name}`;
      const rawBefore = JSON.stringify({ chat: legacyEntry });
      cacheKv.set(legKey, rawBefore);
      const legUnread = signal<ReadonlyMap<string, { count: number; mentions: number; waiting: number }>>(new Map());
      const legSettled = signal(false);
      const legAc = new AbortController();
      const legMounted = wb.mountWorkbenchBottombar(doc.createElement('div') as unknown as HTMLElement, {
        view: signal('tasks'),
        pages: signal([TEST_PAGES.byId.get('chat')!, wb.SETTINGS_PAGE_DESCRIPTOR]),
        pageUnread: legUnread,
        pendingRestartCount: signal(0),
        keyboardOpen: signal(false),
        navigateView: () => {},
        dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as never,
        signal: legAc.signal,
        badgeCache: { storage: cacheStorage, key: legKey, settled: legSettled },
      });
      const legWrap = (legMounted.navElement as unknown as FakeEl).children.find((c) => c.dataset['slotId'] === 'chat')!.children[0]!;
      assert.equal(legWrap.children[1]!.hidden, true, `${name}: primary dropped on frame 0`);
      assert.equal(legWrap.children[2]!.hidden, true, `${name}: secondary dropped on frame 0`);
      assert.equal(legWrap.dataset['dualBadge'], undefined, `${name}: dualBadge unset on frame 0`);
      assert.equal(cacheKv.get(legKey), rawBefore, `${name}: readSeededBadges stays read-only before settle`);
      if (liveAfter) legUnread.value = new Map([['chat', liveAfter]]);
      legSettled.value = true;
      if (liveAfter) {
        assert.equal(legWrap.children[1]!.hidden, false);
        assert.equal(legWrap.children[1]!.textContent, '11');
        assert.equal(legWrap.children[1]!.dataset['kind'], 'attention');
        assert.equal(legWrap.children[2]!.hidden, true);
        assert.equal(legWrap.dataset['dualBadge'], undefined);
        assert.deepEqual(JSON.parse(cacheKv.get(legKey)!).chat, {
          text: '11', tone: 'warn', variant: 'solid', kind: 'attention',
        });
      } else {
        assert.equal(cacheKv.has(legKey), false, `${name}: stale legacy key removed on settle to 0`);
      }
      legAc.abort();
    }

    // Legacy kind='mention' (no waiting secondary) normalizes to 'attention' on frame 0, rewrites storage even on
    // unchanged count '7', and preserves sibling tasks ChromeIndicator.secondary dual badge.
    const normKey = 'imp-ui-v2:badges:legacy:norm';
    const normRaw = JSON.stringify({
      chat: { text: '7', tone: 'warn', variant: 'solid', kind: 'mention' },
      tasks: { text: '10', tone: 'accent', variant: 'solid', secondary: { text: '3', tone: 'danger', variant: 'solid' } },
    });
    cacheKv.set(normKey, normRaw);
    const normUnread = signal<ReadonlyMap<string, { count: number; mentions: number; waiting: number }>>(new Map());
    const normSettled = signal(false);
    const normAc = new AbortController();
    const normMounted = wb.mountWorkbenchBottombar(doc.createElement('div') as unknown as HTMLElement, {
      view: signal('settings'),
      pages: signal([TEST_PAGES.byId.get('chat')!, TEST_PAGES.byId.get('tasks')!, wb.SETTINGS_PAGE_DESCRIPTOR]),
      pageUnread: normUnread,
      pendingRestartCount: signal(0),
      keyboardOpen: signal(false),
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as never,
      signal: normAc.signal,
      badgeCache: { storage: cacheStorage, key: normKey, settled: normSettled },
    });
    const normKids = (normMounted.navElement as unknown as FakeEl).children;
    const normChatWrap = normKids.find((c) => c.dataset['slotId'] === 'chat')!.children[0]!;
    const normTasksWrap = normKids.find((c) => c.dataset['slotId'] === 'tasks')!.children[0]!;
    assert.equal(normChatWrap.children[1]!.hidden, false);
    assert.equal(normChatWrap.children[1]!.textContent, '7');
    assert.equal(normChatWrap.children[1]!.dataset['kind'], 'attention');
    assert.equal(normChatWrap.children[2]!.hidden, true);
    assert.equal(normTasksWrap.children[1]!.textContent, '10');
    assert.equal(normTasksWrap.children[2]!.textContent, '3');
    assert.equal(normTasksWrap.dataset['dualBadge'], 'true');
    assert.equal(cacheKv.get(normKey), normRaw, 'readSeededBadges does not mutate storage before settle');
    normUnread.value = new Map([['chat', { count: 7, mentions: 7, waiting: 0 }]]);
    assert.deepEqual(JSON.parse(cacheKv.get(normKey)!), {
      chat: { text: '7', tone: 'warn', variant: 'solid', kind: 'attention' },
      tasks: { text: '10', tone: 'accent', variant: 'solid', secondary: { text: '3', tone: 'danger', variant: 'solid' } },
    });
    normAc.abort();

    // Active-view mark-read drops 6 -> 4 (same badge DOM node); wait-resolve drops 6 -> 2, then 2 -> 3 plain unread, then hides.
    attView.value = 'chat';
    mCount.value = 0;
    uCount.value = 0;
    wCount.value = 4;
    assert.equal(dWrap.children[1], dPri, 'preserveDom across mark-read');
    assert.equal(dPri.hidden, false);
    assert.equal(dPri.textContent, '4');
    assert.equal(dPri.dataset['kind'], 'attention');
    assert.equal(dSec.hidden, true);
    assert.equal(dWrap.dataset['dualBadge'], undefined);
    assert.equal(dBtn.getAttribute('aria-label'), 'Chat \u00b7 4 waiting on you');
    mCount.value = 2;
    uCount.value = 5;
    wCount.value = 4;
    assert.equal(dPri.textContent, '6');
    wCount.value = 0;
    assert.equal(dPri.textContent, '2');
    assert.equal(dPri.dataset['kind'], 'attention');
    assert.equal(dSec.hidden, true);
    mCount.value = 0;
    uCount.value = 3;
    wCount.value = 2;
    assert.equal(dPri.textContent, '2');
    assert.equal(dPri.dataset['kind'], 'attention');
    wCount.value = 0;
    assert.equal(dWrap.children[1], dPri, 'preserveDom across attention -> unread flip');
    assert.equal(dPri.textContent, '3');
    assert.equal(dPri.tone, 'accent');
    assert.equal(dPri.variant, 'soft');
    assert.equal(dPri.dataset['kind'], 'unread');
    assert.equal(dSec.hidden, true);
    uCount.value = 0;
    assert.equal(dPri.hidden, true);
    assert.equal(dPri.dataset['kind'], undefined);
    assert.equal(dSec.hidden, true);
    assert.equal(dWrap.dataset['dualBadge'], undefined);
    assert.equal(dBtn.getAttribute('aria-label'), 'Chat');
    attAc.abort();

    // CSS contract: forced-colors targets [data-kind='attention'] and obsolete waiting/row-badges rules are deleted.
    const bbCss = readFileSync(resolve(WB_UI, 'bottombar.css'), 'utf8');
    assert.match(bbCss, /@media\s*\(forced-colors:\s*active\)\s*\{[\s\S]*?\.imp-wb-nav-badge\[data-kind='attention'\]\s*\{[\s\S]*?background-color:\s*Highlight;[\s\S]*?color:\s*HighlightText;/);
    assert.doesNotMatch(bbCss, /\[data-kind='waiting'\]/);
    assert.doesNotMatch(bbCss, /\[data-kind='mention'\]/);
    assert.doesNotMatch(bbCss, /\.imp-wb-nav-row-badges\b/);

    // Quiet nav chord hints: imp-tooltip[chord], aria-keyshortcuts, and expanded-rail-only title (0 extra child badges).
    const navKids = (mounted.navElement as unknown as FakeEl).children;
    const chatTip = navKids.find((c) => c.tagName === 'IMP-TOOLTIP' && c.getAttribute('anchor') === chatBtn.id)!;
    const settingsBtn = mounted.buttons.settings as unknown as FakeEl;
    const settingsTip = navKids.find((c) => c.tagName === 'IMP-TOOLTIP' && c.getAttribute('anchor') === settingsBtn.id)!;
    assert.equal(chatBtn.children.length, 3, 'no extra visible shortcut badge added to nav button');
    assert.equal(chatTip.getAttribute('text'), 'Chat');
    assert.equal(chatTip.getAttribute('chord'), 'Mod+1');
    assert.equal(chatBtn.getAttribute('aria-keyshortcuts'), 'Control+1');
    assert.equal(chatBtn.getAttribute('title'), null, 'mobile bottom bar omits duplicate native title');
    assert.equal(settingsBtn.getAttribute('title'), null);
    doc.defaultView.innerWidth = 1440;
    for (const fn of doc.defaultView.listeners.get('resize') ?? []) fn({});
    assert.equal(chatBtn.getAttribute('title'), 'Chat (Ctrl+1)');
    assert.equal(settingsTip.getAttribute('chord'), 'Mod+2');
    assert.equal(settingsBtn.getAttribute('aria-keyshortcuts'), 'Control+2');
    assert.equal(settingsBtn.getAttribute('title'), 'Settings (Ctrl+2)');
    railCollapsed.value = true;
    assert.equal(chatBtn.getAttribute('title'), null, 'collapsed rail omits duplicate native title');
    assert.equal(settingsBtn.getAttribute('title'), null);
    assert.equal(chatTip.getAttribute('chord'), 'Mod+1');
    railCollapsed.value = false;
    pageChords.value = new Map([['settings', { chord: 'g 2', label: 'g 2', aria: '' }]]);
    assert.equal(chatTip.getAttribute('chord'), null);
    assert.equal(chatBtn.getAttribute('aria-keyshortcuts'), null);
    assert.equal(chatBtn.getAttribute('title'), null);
    assert.equal(settingsTip.getAttribute('chord'), 'g 2');
    assert.equal(settingsBtn.getAttribute('aria-keyshortcuts'), null);
    assert.equal(settingsBtn.getAttribute('title'), 'Settings (g 2)');
    ac.abort();

    // Shared upper-right badge contract across ui/components/badge.css, bottombar.css, and swarm agents_pet.
    const badgeCss = readFileSync(resolve(REPO_ROOT, 'clients/web/components/badge.css'), 'utf8');
    const petCss = readFileSync(resolve(REPO_ROOT, 'packages/swarm/ui/agents_pet.css'), 'utf8');
    const petTs = readFileSync(resolve(REPO_ROOT, 'packages/swarm/ui/agents_pet.ts'), 'utf8');
    assert.match(badgeCss, /:scope\[data-corner='top-end'\]\s*\{[\s\S]*?inset-block-start:\s*calc\(0px - var\(--imp-space-1\) - var\(--imp-space-0h\)\);[\s\S]*?inset-inline-end:\s*calc\(0px - var\(--imp-space-2\) - var\(--imp-space-0h\)\);/);
    assert.match(petTs, /countBadge\.dataset\['corner'\]\s*=\s*'top-end'/);
    assert.doesNotMatch(petCss, /inset-block-end:\s*-0\.25rem/, 'legacy bottom-right agents badge rule removed');
  });

  it('createWorkbenchLocalStateStorage persists state.local(persisted) across reloads and drops invalid/proto keys', async () => {
    const backing = new Map<string, string>();
    const fakeStorage = {
      getItem: (k: string) => backing.get(k) ?? null,
      setItem: (k: string, v: string) => { backing.set(k, v); },
      removeItem: (k: string) => { backing.delete(k); },
    };
    const { createState } = await import('../../../../clients/web/core/state.ts');
    const { createMemoryTransport } = await import('../../../../clients/web/core/transports/memory.ts');
    const transport = createMemoryTransport({ storeId: 'default', storeUid: 'uid-local-1' });

    const s1 = createState({
      storeId: 'default',
      transport,
      storage: wb.createWorkbenchLocalStateStorage(fakeStorage),
      channelFactory: null,
      url: null,
    });
    await s1.ready;
    const key = 'widget:swarm.feed:swarm.thread.read';
    const payload = { v: 1, sid: 'default', b: 10, bh: ['m10'], t: { m1: { s: 12, h: ['r12'] } } };
    s1.local('persisted', key, null).value = payload;
    // Written synchronously inside saveLocal before any reload.
    assert.ok(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY));
    s1.dispose();

    // Simulated F5 reload restores persisted widget state before transport connects, without remote cache rows.
    const s2 = createState({
      storeId: 'default',
      transport,
      storage: wb.createWorkbenchLocalStateStorage(fakeStorage),
      channelFactory: null,
      url: null,
    });
    const restored = s2.local('persisted', key, null);
    await s2.ready;
    assert.deepEqual(restored.peek(), payload);
    // Resetting back to fallback removes the key and cleans up empty storage entry.
    restored.value = null;
    assert.equal(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY), false);
    s2.dispose();

    // Malformed JSON, proto keys, close(), and purge() behave safely.
    backing.set(wb.WORKBENCH_LOCAL_STORAGE_KEY, '{not-json');
    const adapter = wb.createWorkbenchLocalStateStorage(fakeStorage);
    assert.deepEqual((await adapter.load()).localPersisted, {});
    backing.set(wb.WORKBENCH_LOCAL_STORAGE_KEY, '{"__proto__":{"polluted":1},"constructor":2,"ok":42}');
    const loaded = (await adapter.load()).localPersisted;
    assert.deepEqual(Object.keys(loaded), ['ok']);
    assert.equal(loaded['ok'], 42);
    await adapter.saveLocal('__proto__', 99);
    await adapter.purge();
    assert.equal(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY), false);
    adapter.close();
    await adapter.saveLocal('afterClose', 1);
    assert.equal(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY), false);
  });

  it('task-47: fetchBootstrap flags 500-node cap and fetchOlderMessages pages /api/feed with deterministic tie order & 404 thread handling', async () => {
    const calls: string[] = [];
    const fakeFetch = (async (input: string | URL) => {
      const url = String(input);
      calls.push(url);
      if (url === '/api/read') {
        const nodes = Array.from({ length: 500 }, (_, i) => ({
          id: i === 0 ? 'm-a' : i === 1 ? 'm-B' : `m-${String(i).padStart(3, '0')}`,
          owner: 'agent:lead',
          updated_at: i < 2 ? 100 : 200 + i,
          body: { body: `msg ${i}`, ...(i < 2 ? { created_at: 100 } : {}) },
        }));
        return new Response(JSON.stringify({ Snapshot: { results: [{ Nodes: [] }, { Nodes: nodes }] } }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      }
      if (url.includes('thread_root_id=missing')) {
        return new Response(JSON.stringify({ error: 'not found' }), { status: 404 });
      }
      if (url.includes('thread_root_id=t-1')) {
        return new Response(JSON.stringify({
          ok: true,
          root: { id: 't-1', owner: 'human:owner', created_at: 50, body: { body: 'root' } },
          replies: [{ id: 'r-1', owner: 'agent:w1', created_at: 60, body: { body: 'edge-only reply' } }],
          has_more: false,
          next_cursor: null,
        }), { status: 200, headers: { 'content-type': 'application/json' } });
      }
      return new Response(JSON.stringify({
        ok: true,
        posts: [{ id: 'm-old', owner: 'human:owner', created_at: 40, body: { body: 'older' } }],
        has_more: true,
        next_cursor: { before_ts: 40, before_id: 'm-old' },
      }), { status: 200, headers: { 'content-type': 'application/json' } });
    }) as unknown as typeof fetch;

    const api = wb.createHttpWorkbenchBackend(fakeFetch);
    const boot = await api.fetchBootstrap({ includeMessages: true, viewerUserName: 'dana' });
    assert.equal(boot.hasMoreMessages, true);
    assert.deepEqual(boot.messages.slice(0, 2).map((m) => [m.id, m.createdMs]), [['m-B', 100], ['m-a', 100]]);

    const chPage = await api.fetchOlderMessages!({
      channel: 'main',
      cursor: { beforeTs: 100, beforeId: 'm-B' },
      limit: 50,
      viewerUserName: 'dana',
    });
    assert.equal(chPage.hasMore, true);
    assert.deepEqual(chPage.nextCursor, { beforeTs: 40, beforeId: 'm-old' });
    assert.equal(chPage.messages[0]?.author, 'dana');
    assert.equal(chPage.messages[0]?.createdMs, 40);

    const thPage = await api.fetchOlderMessages!({ threadRootId: 't-1', cursor: null, limit: 25 });
    assert.equal(thPage.hasMore, false);
    assert.equal(thPage.nextCursor, null);
    assert.deepEqual(thPage.messages.map((m) => [m.id, m.threadId, m.replyTo]), [['t-1', '', ''], ['r-1', 't-1', 't-1']]);

    const miss = await api.fetchOlderMessages!({ threadRootId: 'missing', cursor: null });
    assert.deepEqual(miss, { messages: [], hasMore: false, nextCursor: null });

    assert.deepEqual(calls.slice(1), [
      '/api/feed?channel=main&limit=50&before_ts=100&before_id=m-B',
      '/api/feed?thread_root_id=t-1&limit=25',
      '/api/feed?thread_root_id=missing&limit=75',
    ]);
  });

  it('projects allowlisted trace_delta payloads into compact imp-trace-progress details (task-46)', () => {
    assert.deepEqual(
      shellMod.projectTraceProgressDetail({
        seq: 12,
        agent_id: 'agent:lead-f-99',
        turn: 2,
        step: 1,
        kind: 'model.thought',
        created_at: 1000,
        payload: { text: 'Inspecting reply root', signature: 'must-drop' },
      }),
      { seq: 12, agentId: 'lead-f-99', turn: 2, step: 1, kind: 'model.thought', createdAt: 1000, text: 'Inspecting reply root' },
    );
    assert.deepEqual(
      shellMod.projectTraceProgressDetail({
        seq: 13,
        agent_id: 'lead-f-99',
        turn: 2,
        step: 1,
        kind: 'tool.call',
        created_at: 1010,
        payload: { id: 'c1', name: 'read_file', args: { secret: 'ignored' } },
      }),
      { seq: 13, agentId: 'lead-f-99', turn: 2, step: 1, kind: 'tool.call', createdAt: 1010, tool: 'read_file', callId: 'c1' },
    );
    assert.deepEqual(
      shellMod.projectTraceProgressDetail({
        seq: 14,
        agent_id: 'lead-f-99',
        turn: 2,
        step: 1,
        kind: 'tool.done',
        created_at: 1015,
        payload: { id: 'c1', name: 'read_file', ok: true, output: 'ignored' },
      }),
      { seq: 14, agentId: 'lead-f-99', turn: 2, step: 1, kind: 'tool.done', createdAt: 1015, tool: 'read_file', callId: 'c1', ok: true },
    );
    assert.deepEqual(
      shellMod.projectTraceProgressDetail({
        seq: 15,
        agent_id: 'lead-f-99',
        turn: 2,
        step: 1,
        kind: 'step.done',
        created_at: 1020,
        payload: { thought: 'Done checking', endpoint: 'must-drop', text: 'draft-ignored' },
      }),
      { seq: 15, agentId: 'lead-f-99', turn: 2, step: 1, kind: 'step.done', createdAt: 1020, text: 'Done checking' },
    );
    assert.equal(
      shellMod.projectTraceProgressDetail({
        seq: 16,
        agent_id: 'lead-f-99',
        turn: 2,
        step: 1,
        kind: 'model.chunk',
        created_at: 1025,
        payload: { text: 'draft reply must stay out of trace progress' },
      }),
      null,
    );
    assert.equal(
      shellMod.projectTraceProgressDetail({
        seq: 17,
        agent_id: 'agent:   ',
        turn: 2,
        step: 1,
        kind: 'turn.done',
        created_at: 1030,
        payload: { status: 'completed' },
      }),
      null,
    );
  });

  it('recovers lazy screenshot annotator loads across rotated asset_manifest_hash, transient failures, and errored CSS links', async () => {
    const { buildAnnotatorAssetUrls, createAnnotatorLoader, ensureAnnotatorStylesheet } = feedbackMod;
    const h1 = '4a9ce9d18a479fba';
    const h2 = 'ec3ba375eb8608ab';
    const h3 = '1122334455667788';
    const fakeMod = { IMP_CANVAS_ANNOTATOR_TAG: 'imp-canvas-annotator', ImpCanvasAnnotator: class {} };
    const isValid = (m: unknown): m is typeof fakeMod =>
      Boolean(m && typeof m === 'object' && 'IMP_CANVAS_ANNOTATOR_TAG' in m && 'ImpCanvasAnnotator' in m);

    // (a) Strict same-origin URL construction & rejection of malformed/cross-origin bases or hashes.
    assert.deepEqual(buildAnnotatorAssetUrls(h2.toUpperCase(), ''), {
      hash: h2,
      jsUrl: `/assets/${h2}/ui/components/canvas_annotator.js`,
      cssUrl: `/assets/${h2}/ui/components/canvas_annotator.css`,
    });
    assert.deepEqual(buildAnnotatorAssetUrls(h2, '/imp/'), {
      hash: h2,
      jsUrl: `/imp/assets/${h2}/ui/components/canvas_annotator.js`,
      cssUrl: `/imp/assets/${h2}/ui/components/canvas_annotator.css`,
    });
    assert.equal(
      buildAnnotatorAssetUrls(h2, 'https://app.example/sub/', 'https://app.example')?.jsUrl,
      `/sub/assets/${h2}/ui/components/canvas_annotator.js`,
    );
    for (const [hash, base, origin] of [
      ['not-a-hash', '', undefined],
      ['../etc/passwd000', '', undefined],
      [h2, '//evil.example', 'https://app.example'],
      [h2, 'https://evil.example/sub', 'https://app.example'],
      [h2, 'https://app.example/sub', undefined],
      [h2, '/sub/../other', undefined],
      [h2, '/sub?x=1', undefined],
      [h2, 'relative/path', undefined],
    ] as const) {
      assert.equal(buildAnnotatorAssetUrls(hash, base, origin), null, `expected null for (${hash}, ${base})`);
    }

    // (b) Fresh bundle: single-flight importPrimary(), zero /api/version probes, cached afterward.
    {
      let primaryCalls = 0;
      let probes = 0;
      const urls: string[] = [];
      const cssCalls: string[] = [];
      const loader = createAnnotatorLoader({
        importPrimary: async () => {
          primaryCalls++;
          await new Promise((r) => setTimeout(r, 5));
          return fakeMod;
        },
        importUrl: async (u) => { urls.push(u); return fakeMod; },
        loadCss: async (u) => { cssCalls.push(u); return true; },
        isValidModule: isValid,
      });
      const req = {
        cssUrl: `/assets/${h1}/ui/components/canvas_annotator.css`,
        assetBase: '',
        bootHash: h1,
        isBundleStale: () => false,
        resolveLatestHash: async () => { probes++; return h1; },
      };
      const [a, b] = await Promise.all([loader.load(req), loader.load(req)]);
      const c = await loader.load(req);
      assert.equal(a, fakeMod);
      assert.equal(b, fakeMod);
      assert.equal(c, fakeMod);
      assert.equal(primaryCalls, 1);
      assert.equal(probes, 0);
      assert.deepEqual(urls, []);
      assert.deepEqual(cssCalls, [req.cssUrl, req.cssUrl]);
    }

    // (c) Unannounced manifest rotation (primary 404 after hot swap/restart): probes latest hash & recovers with base_path.
    {
      let primaryCalls = 0;
      const probeForces: boolean[] = [];
      const urls: string[] = [];
      const cssCalls: string[] = [];
      const loader = createAnnotatorLoader({
        importPrimary: async () => {
          primaryCalls++;
          throw new TypeError(`Failed to fetch dynamically imported module: /imp/assets/${h1}/ui/components/canvas_annotator.js`);
        },
        importUrl: async (u) => { urls.push(u); return fakeMod; },
        loadCss: async (u) => { cssCalls.push(u); return u.includes(h2); },
        isValidModule: isValid,
      });
      const mod = await loader.load({
        cssUrl: `/imp/assets/${h1}/ui/components/canvas_annotator.css`,
        assetBase: '/imp',
        bootHash: h1,
        isBundleStale: () => false,
        resolveLatestHash: async (force) => { probeForces.push(force); return h2; },
      });
      assert.equal(mod, fakeMod);
      assert.equal(primaryCalls, 1);
      assert.deepEqual(probeForces, [true]);
      assert.deepEqual(urls, [`/imp/assets/${h2}/ui/components/canvas_annotator.js`]);
      assert.deepEqual(cssCalls, [
        `/imp/assets/${h1}/ui/components/canvas_annotator.css`,
        `/imp/assets/${h2}/ui/components/canvas_annotator.css`,
      ]);
      // Subsequent open re-ensures the recovered h2 stylesheet, not stale h1.
      await loader.load({
        cssUrl: `/imp/assets/${h1}/ui/components/canvas_annotator.css`,
        assetBase: '/imp',
        bootHash: h1,
      });
      assert.equal(cssCalls.at(-1), `/imp/assets/${h2}/ui/components/canvas_annotator.css`);
    }

    // (d) Known-stale bundle (deferred reload / CSS-only swap): skips 404ing primary, and recovers on double rotation.
    {
      let primaryCalls = 0;
      const urls: string[] = [];
      const loader = createAnnotatorLoader({
        importPrimary: async () => { primaryCalls++; throw new Error('must not fetch stale primary'); },
        importUrl: async (u) => {
          urls.push(u);
          if (u.includes(h2)) throw new TypeError('404 rotated again');
          return fakeMod;
        },
        loadCss: async () => true,
        isValidModule: isValid,
      });
      const mod = await loader.load({
        cssUrl: `/assets/${h1}/ui/components/canvas_annotator.css`,
        assetBase: '',
        bootHash: h1,
        isBundleStale: () => true,
        resolveLatestHash: async (force) => (force ? h3 : h2),
      });
      assert.equal(mod, fakeMod);
      assert.equal(primaryCalls, 0);
      assert.deepEqual(urls, [
        `/assets/${h2}/ui/components/canvas_annotator.js`,
        `/assets/${h3}/ui/components/canvas_annotator.js`,
      ]);
    }

    // (e) Plugin-only ui_version bump (same asset_manifest_hash): stays on importPrimary().
    {
      let primaryCalls = 0;
      const urls: string[] = [];
      const loader = createAnnotatorLoader({
        importPrimary: async () => { primaryCalls++; return fakeMod; },
        importUrl: async (u) => { urls.push(u); return fakeMod; },
        loadCss: async () => true,
        isValidModule: isValid,
      });
      const mod = await loader.load({
        cssUrl: `/assets/${h1}/ui/components/canvas_annotator.css`,
        assetBase: '',
        bootHash: h1,
        isBundleStale: () => true,
        resolveLatestHash: async () => h1,
      });
      assert.equal(mod, fakeMod);
      assert.equal(primaryCalls, 1);
      assert.deepEqual(urls, []);
    }

    // (f) Offline failure + user Retry, transient same-hash ?retry=N, timeout, and invalid module export.
    {
      let online = false;
      const urls: string[] = [];
      const loader = createAnnotatorLoader({
        importPrimary: async () => { throw new TypeError('offline'); },
        importUrl: async (u) => {
          urls.push(u);
          if (!online) throw new TypeError('still offline');
          return fakeMod;
        },
        loadCss: async () => online,
        isValidModule: isValid,
      });
      const req = {
        cssUrl: `/assets/${h1}/ui/components/canvas_annotator.css`,
        assetBase: '',
        bootHash: h1,
        resolveLatestHash: async () => (online ? h1 : null),
      };
      await assert.rejects(() => loader.load(req), /offline/);
      online = true;
      assert.equal(await loader.load(req), fakeMod);
      assert.deepEqual(urls, [`/assets/${h1}/ui/components/canvas_annotator.js?retry=1`]);

      const timeoutLoader = createAnnotatorLoader({
        importPrimary: () => new Promise(() => {}),
        importUrl: async () => ({} as typeof fakeMod),
        loadCss: async () => true,
        isValidModule: isValid,
        timeoutMs: 15,
      });
      await assert.rejects(
        () => timeoutLoader.load({ cssUrl: '', assetBase: '', bootHash: h1, resolveLatestHash: async () => h2 }),
        /Invalid screenshot annotator module/,
      );
    }

    // (g) Cached JS + 404 CSS after rotation refreshes CSS from the latest hash without blocking JS return.
    {
      const cssCalls: string[] = [];
      const loader = createAnnotatorLoader({
        importPrimary: async () => fakeMod,
        importUrl: async () => fakeMod,
        loadCss: async (u) => { cssCalls.push(u); return u.includes(h2); },
        isValidModule: isValid,
      });
      const mod = await loader.load({
        cssUrl: `/assets/${h1}/ui/components/canvas_annotator.css`,
        assetBase: '',
        bootHash: h1,
        resolveLatestHash: async () => h2,
      });
      assert.equal(mod, fakeMod);
      await new Promise((r) => setTimeout(r, 10));
      assert.deepEqual(cssCalls, [
        `/assets/${h1}/ui/components/canvas_annotator.css`,
        `/assets/${h2}/ui/components/canvas_annotator.css`,
      ]);
    }

    // (h) ensureAnnotatorStylesheet replaces errored or stale-href <link> tags and reuses loaded (?v=) ones.
    {
      interface FakeLink {
        rel: string;
        sheet: object | null;
        dataset: Record<string, string>;
        attrs: Map<string, string>;
        listeners: Map<string, Set<() => void>>;
        removed: boolean;
        getAttribute(k: string): string | null;
        setAttribute(k: string, v: string): void;
        addEventListener(k: string, fn: () => void): void;
        removeEventListener(k: string, fn: () => void): void;
        remove(): void;
        fire(k: string): void;
      }
      const headLinks: FakeLink[] = [];
      const makeLink = (): FakeLink => {
        const l: FakeLink = {
          rel: '',
          sheet: null,
          dataset: {},
          attrs: new Map(),
          listeners: new Map(),
          removed: false,
          getAttribute: (k) => l.attrs.get(k) ?? null,
          setAttribute: (k, v) => { l.attrs.set(k, v); },
          addEventListener: (k, fn) => {
            let s = l.listeners.get(k);
            if (!s) { s = new Set(); l.listeners.set(k, s); }
            s.add(fn);
          },
          removeEventListener: (k, fn) => { l.listeners.get(k)?.delete(fn); },
          remove: () => {
            l.removed = true;
            const idx = headLinks.indexOf(l);
            if (idx >= 0) headLinks.splice(idx, 1);
          },
          fire: (k) => { for (const fn of [...(l.listeners.get(k) ?? [])]) fn(); },
        };
        return l;
      };
      const fakeDoc = {
        defaultView: {},
        head: { append: (el: FakeLink) => { headLinks.push(el); } },
        createElement: () => makeLink(),
        querySelector: () => headLinks.find((l) => l.dataset['impLazy'] === 'canvas-annotator') ?? null,
      } as unknown as Document;

      const css1 = `/assets/${h1}/ui/components/canvas_annotator.css`;
      const css2 = `/assets/${h2}/ui/components/canvas_annotator.css`;
      const p1 = ensureAnnotatorStylesheet(fakeDoc, css1);
      const first = headLinks[0]!;
      first.fire('error');
      assert.equal(await p1, false);
      assert.equal(first.dataset['impLazyState'], 'error');

      // Retry with same URL replaces the errored link instead of waiting for timeout.
      const p2 = ensureAnnotatorStylesheet(fakeDoc, css1);
      const second = headLinks[0]!;
      assert.equal(first.removed, true);
      assert.notEqual(second, first);

      // Replacing an in-flight stale link with rotated h2 cancels p2 cleanly and loads h2.
      const p3 = ensureAnnotatorStylesheet(fakeDoc, css2);
      const third = headLinks[0]!;
      assert.equal(second.removed, true);
      assert.equal(await p2, false);
      third.sheet = {};
      third.fire('load');
      assert.equal(await p3, true);
      assert.equal(third.dataset['impLazyState'], 'loaded');

      // Cache-busted (?v=...) loaded link is reused without re-appending.
      third.setAttribute('href', `${css2}?v=deadbeef`);
      assert.equal(await ensureAnnotatorStylesheet(fakeDoc, css2), true);
      assert.equal(headLinks.length, 1);
      assert.equal(headLinks[0], third);
    }
  });

  it('26. Tasks & Flywheel dynamic [[ui.pages]] URL routing, breadcrumbs, orderedNavPages & badge counts (task-6477, task-312)', () => {
    assert.equal((wb as Record<string, unknown>)['WORKBENCH_VIEW_IDS'], undefined, 'WORKBENCH_VIEW_IDS must be deleted');
    assert.deepEqual(
      TEST_PAGES.orderedNavPages.map((p) => p.id),
      ['chat', 'tasks', 'flywheel', 'agents', 'quota', 'settings'],
    );

    const fwParsed = wb.parseWorkbenchParams(
      new URLSearchParams('?view=flywheel&window=24h&executor=alpha&source=feedback'),
      TEST_PAGES,
    );
    assert.equal(fwParsed.view, 'flywheel');
    assert.equal(fwParsed.executor, 'alpha');
    assert.equal(fwParsed.source, 'feedback');
    assert.equal(fwParsed.window, '24h');
    const fwSer = wb.serializeWorkbenchParams(new URLSearchParams(''), fwParsed, TEST_PAGES);
    assert.equal(fwSer.toString(), 'view=flywheel&window=24h&executor=alpha&source=feedback');

    const parsed = wb.parseWorkbenchParams(new URLSearchParams('?view=tasks&focus=inbox&task=t-42'), TEST_PAGES);
    assert.equal(parsed.view, 'tasks');
    assert.equal(parsed.focus, 'inbox');
    assert.equal(parsed.task, 't-42');

    const ser = wb.serializeWorkbenchParams(new URLSearchParams(''), parsed, TEST_PAGES);
    assert.equal(ser.toString(), 'view=tasks&task=t-42&focus=inbox');

    const popped: wb.WorkbenchViewId[] = [];
    const patched: Array<Partial<wb.WorkbenchParams>> = [];
    const actions = {
      onPopDetail: (v: wb.WorkbenchViewId) => { popped.push(v); },
      onPatchParams: (p: Partial<wb.WorkbenchParams>) => { patched.push(p); },
    };
    const crumbs = wb.buildWorkbenchBreadcrumbs(parsed, {}, null, actions, undefined, TEST_PAGES);
    assert.deepEqual(crumbs.map((c) => c.label), ['Tasks', 'inbox', 't-42']);
    crumbs[0]!.onActivate?.();
    assert.deepEqual(popped, ['tasks']);
    crumbs[1]!.onActivate?.();
    assert.deepEqual(patched, [{ focus: 'inbox', task: '' }]);

    assert.equal(wb.formatNavBadgeCount(0), '');
    assert.equal(wb.formatNavBadgeCount(1), '1');
    assert.equal(wb.formatNavBadgeCount(99), '99');
    assert.equal(wb.formatNavBadgeCount(100), '99+');
    assert.equal(wb.formatNavBadgeCount(10, 9), '9+');
    assert.equal(wb.formatNavBadgeCount(1000, 999), '999+');

    const iconSrc = readFileSync(resolve(REPO_ROOT, 'clients/web/components/icon.ts'), 'utf8');
    assert.match(iconSrc, /'check-square'\s*:\s*\[/, 'check-square icon must exist in clients/web/components/icon.ts');
    const badgeCss = readFileSync(resolve(REPO_ROOT, 'clients/web/components/badge.css'), 'utf8');
    assert.match(
      badgeCss,
      /:scope\[data-tone='warn'\]:not\(\[data-variant='dot'\]\):not\(\[data-variant='solid'\]\)/,
      'solid warn badge must keep cutout ring instead of dashed border',
    );
  });

  it('resolves shared list-detail page-split modes, ratio clamping/storage, collapse arrays, and agent detail gating', async () => {
    const wbMod = await import('../index.ts');
    assert.equal(wbMod.resolvePageSplitMode(false, 1680), 'closed');
    assert.equal(wbMod.resolvePageSplitMode(true, 375), 'stack');
    assert.equal(wbMod.resolvePageSplitMode(true, 767), 'stack');
    assert.equal(wbMod.resolvePageSplitMode(true, 768), 'drawer');
    assert.equal(wbMod.resolvePageSplitMode(true, 1024), 'drawer');
    assert.equal(wbMod.resolvePageSplitMode(true, 1119), 'drawer');
    assert.equal(wbMod.resolvePageSplitMode(true, 1120), 'split');
    assert.equal(wbMod.resolvePageSplitMode(true, 1680), 'split');

    assert.equal(wbMod.clampPageSplitRatio(0.1, 0.6), 0.28);
    assert.equal(wbMod.clampPageSplitRatio(0.95, 0.6), 0.82);
    assert.equal(wbMod.clampPageSplitRatio(0.5126, 0.6), 0.513);
    assert.equal(wbMod.clampPageSplitRatio(Number.NaN, 0.6), 0.6);
    assert.equal(wbMod.clampPageSplitRatio('bad', 0.6), 0.6);

    assert.equal(wbMod.parseStoredSplitRatio(null, 0.6), 0.6);
    assert.equal(wbMod.parseStoredSplitRatio('{bad', 0.6), 0.6);
    assert.equal(wbMod.parseStoredSplitRatio('{"ratio":0.52}', 0.6), 0.52);
    assert.equal(wbMod.parseStoredSplitRatio('{"ratio":0.99}', 0.6), 0.82);
    assert.equal(wbMod.parseStoredSplitRatio('{"other":1}', 0.6), 0.6);

    // Supports both ImpSplit's boolean[] and index-list number[] payloads.
    assert.equal(wbMod.isSplitPaneCollapsed([false, true], 1), true);
    assert.equal(wbMod.isSplitPaneCollapsed([false, false], 1), false);
    assert.equal(wbMod.isSplitPaneCollapsed([1], 1), true);
    assert.equal(wbMod.isSplitPaneCollapsed([0], 1), false);
    assert.equal(wbMod.isSplitPaneCollapsed(undefined, 1), false);

    // Generic split detail gating lives in Workbench; swarm owns the agents split declaration & isDetailOpen hook.
    assert.equal((wbMod as Record<string, unknown>)['hasWorkbenchAgentDetail'], undefined);
    const agentsSplitPage = wbMod.normalizeWorkbenchPageInput({
      id: 'agents',
      plugin: 'swarm',
      title: 'Agents',
      icon: 'cat',
      mode: 'module',
      layout: 'split',
      widget: 'swarm.agents',
      detailWidget: 'swarm.agent_detail',
      detailParam: 'agent',
      params: ['agent', 'human', 'focus', 'status', 'q'],
      split: { ratios: [0.6, 0.4], minSizesPx: [360, 320], persistKey: 'swarm.agents.split', allowSwapFloat: false },
    })!;
    assert.equal(wbMod.isPageDetailOpen(agentsSplitPage, { view: 'agents', agent: 'lead' }), true);
    assert.equal(wbMod.isPageDetailOpen(agentsSplitPage, { view: 'agents', agent: '' }), false);
    assert.equal(wbMod.pagePrimaryPaneId(agentsSplitPage), 'pane-agents');
    assert.equal(wbMod.pageDetailPaneId(agentsSplitPage), 'pane-agents-detail');

    // packages/swarm/plugin.toml declares agents as a 2-pane split while default.layout.json keeps only settings.
    const layout = JSON.parse(readFileSync(resolve(WB_UI, 'layouts/default.layout.json'), 'utf8')) as {
      document: { root: { children: Array<{ id: string; children?: Array<{ id: string }> }> } };
    };
    const views = layout.document.root.children.find((c) => c.id === 'views')?.children ?? [];
    assert.deepEqual(views.map((v) => v.id), ['settings']);
    const swarmToml = readFileSync(resolve(REPO_ROOT, 'packages/swarm/plugin.toml'), 'utf8');
    assert.match(swarmToml, /id = "agents"[\s\S]*?layout = "split"[\s\S]*?detail_widget = "swarm\.agent_detail"[\s\S]*?detail_param = "agent"[\s\S]*?persist_key = "swarm\.agents\.split"/);
    const modelsToml = readFileSync(resolve(REPO_ROOT, 'packages/models/plugin.toml'), 'utf8');
    assert.match(modelsToml, /id = "quota"[\s\S]*?layout = "split"[\s\S]*?detail_widget = "models\.quota_detail"[\s\S]*?detail_param = "focus"[\s\S]*?persist_key = "models\.quota\.split"/);
  });

  it('resolves unified layered Escape precedence and filter-safe [[ui.pages]] unwind keys (task-334)', async () => {
    const wbMod = await import('../index.ts');
    const chatPg = TEST_PAGES.byId.get('chat')!;
    const tasksPg = TEST_PAGES.byId.get('tasks')!;
    const agentsPg = TEST_PAGES.byId.get('agents')!;
    const quotaPg = TEST_PAGES.byId.get('quota')!;
    const fwPg = TEST_PAGES.byId.get('flywheel')!;
    const settingsPg = TEST_PAGES.byId.get('settings')!;
    const diffPg = wbMod.normalizeWorkbenchPageInput({
      id: 'diff', plugin: 'diff', title: 'Diff', icon: 'code', nav: 'none',
      mode: 'module', layout: 'pane', widget: 'diff.view',
      params: ['change', 'rev', 'base', 'tab', 'task', 'section', 'focus', 'scope', 'filter', 'q'],
      filterParams: ['tab', 'filter', 'q'],
      unwindParams: ['focus', 'section', 'base', 'rev', 'change'],
    })!;
    const notesPg = wbMod.normalizeWorkbenchPageInput({
      id: 'notes', plugin: 'notes', title: 'Notes', icon: 'file-text', nav: 'none',
      mode: 'module', layout: 'split', widget: 'notes.list', detailWidget: 'notes.detail', detailParam: 'item',
      params: ['item', 'sub', 'tag'], filterParams: ['tag'], unwindParams: ['sub', 'item', 'tag'],
    })!;
    const base = {
      topLayer: 'pane' as const,
      hasOverlay: false,
      omniboxPopupOpen: false,
      pageSearchOpen: false,
      constructOpen: false,
      constructFocused: false,
      constructTarget: null as 'split' | 'tab' | null,
      nonEmptyEditable: false,
      page: chatPg,
      params: { view: 'chat', thread: 't-1', q: 'keep' },
    };

    // Overlays, non-base/pane layers, and open omnibox trigger popups always win over detail.
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, hasOverlay: true }), { kind: 'none' });
    for (const topLayer of ['float', 'popover', 'drawer', 'modal', 'confirm'] as const) {
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer }), { kind: 'none' });
    }
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, omniboxPopupOpen: true }), { kind: 'none' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, pageSearchOpen: true, omniboxPopupOpen: true }), { kind: 'close_page_search' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, pageSearchOpen: true, hasOverlay: true }), { kind: 'none' });

    // Focused or tab-mode ui_construct dismisses before detail; unfocused split dismisses only after detail clears.
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, constructOpen: true, constructTarget: 'tab' }), { kind: 'dismiss_construct' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, constructOpen: true, constructTarget: 'split', constructFocused: true }), { kind: 'dismiss_construct' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, constructOpen: true, constructTarget: 'split' }), { kind: 'unwind_detail', keys: ['thread'] });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, params: { view: 'chat' }, constructOpen: true, constructTarget: 'split' }), { kind: 'dismiss_construct' });

    // Non-empty editable blurs first only when a detail/construct surface is open.
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, nonEmptyEditable: true }), { kind: 'blur_editable' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, params: { view: 'chat' }, nonEmptyEditable: true }), { kind: 'none' });

    // Every registered and dynamic [[ui.pages]] route unwinds from both 'base' and 'pane' without treating filters as detail.
    for (const topLayer of ['base', 'pane'] as const) {
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: chatPg, params: { view: 'chat', thread: 't-1' } }), { kind: 'unwind_detail', keys: ['thread'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: tasksPg, params: { view: 'tasks', task: 'task-1', focus: 'ws-1' } }), { kind: 'unwind_detail', keys: ['task', 'focus'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: tasksPg, params: { view: 'tasks', focus: 'ws-1' } }), { kind: 'unwind_detail', keys: ['focus'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: agentsPg, params: { view: 'agents', agent: 'lead' } }), { kind: 'unwind_detail', keys: ['agent'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: agentsPg, params: { view: 'agents', human: 'alice' }, splitDetailOpen: true }), { kind: 'unwind_detail', keys: ['human'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: agentsPg, params: { view: 'agents', q: 'beta', status: 'working' } }), { kind: 'none' });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: quotaPg, params: { view: 'quota', focus: 'slot:a', model: 'm-1' } }), { kind: 'unwind_detail', keys: ['focus', 'model'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: quotaPg, params: { view: 'quota', pool: 'slot:a' }, splitDetailOpen: true }), { kind: 'unwind_detail', keys: ['pool'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: quotaPg, params: { view: 'quota', tab: 'models', q: 'pro', window: '24h' } }), { kind: 'none' });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: diffPg, params: { view: 'diff', change: 'cl:1', focus: 'f:1', tab: 'tour' } }), { kind: 'unwind_detail', keys: ['focus', 'change'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: fwPg, params: { view: 'flywheel', focus: 's1', executor: 'local' } }), { kind: 'unwind_detail', keys: ['focus'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: fwPg, params: { view: 'flywheel', executor: 'local', source: 'ci', window: '24h' } }), { kind: 'none' });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: settingsPg, params: { view: 'settings', section: 'models', q: 'k' } }), { kind: 'unwind_detail', keys: ['section'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: settingsPg, params: { view: 'settings', q: 'k', modified: '1' } }), { kind: 'none' });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: notesPg, params: { view: 'notes', item: 'n-1', sub: 's-2', tag: 'keep' } }), { kind: 'unwind_detail', keys: ['item', 'sub'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: notesPg, params: { view: 'notes', tag: 'keep' } }), { kind: 'none' });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: undefined, params: { view: 'adhoc', thread: 't-9' } }), { kind: 'unwind_detail', keys: ['thread'] });
      assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer, page: settingsPg, params: { view: 'settings', thread: 't-9' }, headlessDetailOpen: true }), { kind: 'unwind_detail', keys: ['thread'] });
    }
    assert.deepEqual(wbMod.collectPageEscapeUnwindKeys(notesPg, { view: 'notes', sub: 's-2', tag: 'keep' }), ['sub']);
  });

  it('resolves Escape filter-clearing precedence ladder and collectPageEscapeFilterKeys (task-392)', async () => {
    const wbMod = await import('../index.ts');
    const chatPg = TEST_PAGES.byId.get('chat')!;
    const tasksPg = TEST_PAGES.byId.get('tasks')!;
    const quotaPg = TEST_PAGES.byId.get('quota')!;
    const fwPg = TEST_PAGES.byId.get('flywheel')!;
    const settingsPg = TEST_PAGES.byId.get('settings')!;
    const diffPg = wbMod.normalizeWorkbenchPageInput({
      id: 'diff', plugin: 'diff', title: 'Diff', icon: 'code', nav: 'none',
      mode: 'module', layout: 'pane', widget: 'diff.view',
      params: ['change', 'rev', 'base', 'tab', 'task', 'section', 'focus', 'scope', 'filter', 'q'],
      filterParams: ['tab', 'filter', 'q'],
      unwindParams: ['focus', 'section', 'base', 'rev', 'change'],
    })!;
    const viewsPg = wbMod.normalizeWorkbenchPageInput({
      id: 'views', plugin: 'views', title: 'Views', icon: 'eye', nav: 'primary',
      mode: 'module', layout: 'split', widget: 'views.catalog', detailWidget: 'views.host', detailParam: 'view_id',
      params: ['view_id', 'tab', 'section', 'origin', 'status', 'workbench', 'q'],
      paramDefaults: { status: 'active' },
      filterParams: ['tab', 'origin', 'status', 'q'],
      unwindParams: ['section', 'view_id'],
    })!;
    const base = {
      topLayer: 'pane' as const,
      hasOverlay: false,
      omniboxPopupOpen: false,
      pageSearchOpen: false,
      constructOpen: false,
      constructFocused: false,
      constructTarget: null as 'split' | 'tab' | null,
      nonEmptyEditable: false,
      page: chatPg,
      params: { view: 'chat', channel: 'ops', thread: 't-1', filter: 'waiting', q: 'foo' },
      detailFocused: true,
      detailFilterActive: true,
      primaryFilterActive: true,
    };

    // Strict ladder: overlay -> non-base/pane -> page search -> omnibox popup -> focused/tab construct
    // -> non-empty non-filter editable blur -> focused detail filter -> detail unwind -> unfocused construct
    // -> primary filter -> none.
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, hasOverlay: true }), { kind: 'none' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, topLayer: 'popover' }), { kind: 'none' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, pageSearchOpen: true, omniboxPopupOpen: true }), { kind: 'close_page_search' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, omniboxPopupOpen: true }), { kind: 'none' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, constructOpen: true, constructTarget: 'tab' }), { kind: 'dismiss_construct' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, constructOpen: true, constructTarget: 'split', constructFocused: true }), { kind: 'dismiss_construct' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, nonEmptyEditable: true }), { kind: 'blur_editable' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction(base), { kind: 'clear_filter', scope: 'detail' });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, detailFocused: false }), { kind: 'unwind_detail', keys: ['thread'] });
    assert.deepEqual(wbMod.resolveWorkbenchEscapeAction({ ...base, detailFilterActive: false }), { kind: 'unwind_detail', keys: ['thread'] });
    assert.deepEqual(
      wbMod.resolveWorkbenchEscapeAction({ ...base, params: { view: 'chat', filter: 'waiting' }, detailFocused: false, detailFilterActive: false, constructOpen: true, constructTarget: 'split' }),
      { kind: 'dismiss_construct' },
    );
    assert.deepEqual(
      wbMod.resolveWorkbenchEscapeAction({ ...base, params: { view: 'chat', filter: 'waiting' }, detailFocused: false, detailFilterActive: false, nonEmptyEditable: true }),
      { kind: 'blur_editable' },
    );
    assert.deepEqual(
      wbMod.resolveWorkbenchEscapeAction({ ...base, params: { view: 'chat', filter: 'waiting' }, detailFocused: false, detailFilterActive: false }),
      { kind: 'clear_filter', scope: 'primary' },
    );
    // Focused filter input clears its own scope immediately even when non-empty or while detail is open.
    assert.deepEqual(
      wbMod.resolveWorkbenchEscapeAction({ ...base, detailFocused: false, detailFilterActive: false, nonEmptyEditable: true, filterInputFocused: true }),
      { kind: 'clear_filter', scope: 'primary' },
    );
    assert.deepEqual(
      wbMod.resolveWorkbenchEscapeAction({ ...base, params: { view: 'chat' }, detailFocused: false, detailFilterActive: false, primaryFilterActive: false }),
      { kind: 'none' },
    );

    // collectPageEscapeFilterKeys strips only active filter params and preserves navigation/window context.
    assert.deepEqual(wbMod.collectPageEscapeFilterKeys(chatPg, { view: 'chat', channel: 'ops', q: 'all', filter: 'waiting' }), ['q', 'filter']);
    assert.deepEqual(wbMod.collectPageEscapeFilterKeys(tasksPg, { view: 'tasks', tab: 'explore', scope: 'all', status: 'all', filter: 'needs_you', q: '#ui' }), ['filter', 'q']);
    assert.deepEqual(wbMod.collectPageEscapeFilterKeys(quotaPg, { view: 'quota', tab: 'models', window: '7d', q: 'pro' }), ['q']);
    assert.deepEqual(wbMod.collectPageEscapeFilterKeys(fwPg, { view: 'flywheel', window: '4d', executor: 'local', source: 'all' }), ['executor']);
    assert.deepEqual(wbMod.collectPageEscapeFilterKeys(settingsPg, { view: 'settings', section: 'ui', q: 'k', modified: '1' }), ['q', 'modified']);
    assert.deepEqual(wbMod.collectPageEscapeFilterKeys(diffPg, { view: 'diff', change: 'cl:1', rev: '2', base: '1', tab: 'files', filter: 'unresolved', q: 'x' }), ['filter', 'q']);
    assert.deepEqual(wbMod.collectPageEscapeFilterKeys(viewsPg, { view: 'views', tab: 'catalog', workbench: 'wb-1', origin: 'all', status: 'active', q: '' }), []);
    assert.deepEqual(wbMod.collectPageEscapeFilterKeys(viewsPg, { view: 'views', tab: 'catalog', workbench: 'wb-1', origin: 'plugin', status: 'all', q: 'foo' }), ['origin', 'status', 'q']);
    const wbFilterPg = wbMod.normalizeWorkbenchPageInput({
      id: 'custom_wb', plugin: 'custom', title: 'Custom', icon: 'eye', nav: 'none',
      mode: 'module', layout: 'pane', widget: 'custom.pane',
      params: ['workbench', 'workspace', 'q'],
      filterParams: ['workbench', 'workspace', 'q'],
    })!;
    assert.deepEqual(
      wbMod.collectPageEscapeFilterKeys(wbFilterPg, { view: 'custom_wb', workbench: 'wb-1', workspace: 'repo-1', q: 'x' }),
      ['workspace', 'q'],
    );
    assert.deepEqual(wbMod.collectPageEscapeFilterKeys(undefined, { view: 'adhoc', q: 'z', filter: 'f' }), ['q', 'filter']);
  });

  it('reserves shell, topbar, and settings geometry for zero-CLS loading and single-pass reveal', () => {
    const shellCss = readFileSync(resolve(WB_UI, 'shell.css'), 'utf8');
    const shellTs = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    const topbarCss = readFileSync(resolve(WB_UI, 'topbar.css'), 'utf8');
    const settingsCss = readFileSync(resolve(WB_UI, 'settings.css'), 'utf8');
    const settingsTs = readFileSync(resolve(WB_UI, 'settings.ts'), 'utf8');

    // Plugin-populated chrome stays visibility:hidden (preserving geometry) until plugins settle.
    assert.match(
      shellCss,
      /\[data-plugins-pending='true'\]\s*:is\(\.imp-wb-nav,\s*\.imp-wb-topbar-right,\s*\.imp-omnibox-actions\)\s*\{\s*visibility:\s*hidden;/,
    );
    assert.match(shellCss, /imp-pane\[data-boot-detail='true'\]\s*>\s*\.imp-wb-slot\s*>\s*\*\s*\{\s*animation:\s*none;/);
    // Detail pane must unhide before applying split sizes, and desktop split transitions restore feed scroll.
    const hideIdx = shellTs.indexOf('detailPane.hidden = hideDetail;');
    const sizesIdx = shellTs.indexOf('split.sizes = [a, b];');
    assert.ok(hideIdx > 0 && sizesIdx > hideIdx, 'detailPane.hidden must update before split.sizes');
    assert.match(shellTs, /desktopSplit !== entry\.lastDesktopSplit && entry\.lastVisibleFeedKey === streamKey/);

    // Topbar Back and title keep stable block-size and inline-start offset across root-action/depth hydration (0px overlap).
    assert.match(topbarCss, /\.imp-wb-back-btn\s*\{[^}]*margin-inline-start:\s*calc\(0px - var\(--imp-space-2\)\);/s);
    assert.match(topbarCss, /\.imp-wb-topbar-title\s*\{[^}]*min-block-size:\s*var\(--imp-control-md\);[^}]*margin-inline-start:\s*calc\(0px - var\(--imp-space-1\)\);/s);
    assert.match(topbarCss, /\.imp-wb-topbar-tab-count\s*\{[^}]*min-inline-size:\s*1ch;[^}]*font-variant-numeric:\s*tabular-nums lining-nums;/s);

    // Settings reserves scrollbar gutter, single-line meta row, first category visibility, and opacity-only reveal.
    const baseCss = readFileSync(resolve(REPO_ROOT, 'clients/web/theme/base.css'), 'utf8');
    assert.match(settingsCss, /scrollbar-gutter:\s*stable;/);
    assert.match(settingsCss, /flex-wrap:\s*nowrap;[^}]*min-block-size:\s*calc\(var\(--imp-fs-2xs\) \* 1\.25\);/s);
    assert.match(settingsCss, /section\.imp-wb-settings-cat:first-of-type\s*\{\s*content-visibility:\s*visible;/);
    assert.match(baseCss, /\[hidden\]:not\(\[hidden='until-found'\]\)\s*\{\s*display:\s*none;\s*\}/);
    assert.match(
      settingsCss,
      /\.imp-wb-settings-body > \[data-reveal='ready'\]\s*\{[^}]*transition:\s*opacity var\(--imp-duration-normal\) var\(--imp-ease-standard\);[^}]*@starting-style\s*\{\s*opacity:\s*0;/s,
    );
    assert.match(settingsTs, /performance\.now\(\) - loadingSince >= LOADING_DELAY_MS/);
    assert.match(settingsTs, /tierDurationMs\('normal', content\) > 0/);
    assert.match(settingsTs, /delete content\.dataset\['reveal'\]/);
  });

  it('27. Mobile M1.3a: Paired Devices helpers, ImpClient API wrapper, ISO/IEC 18004 QR encoder & zero-persistence hygiene (task-131)', async () => {
    const { createImpClient } = await import('@imp/core/host/client');
    type Dev = import('../index.ts').PairedDeviceSummary;
    const mkDev = (over: Partial<Dev> & { device_id: string }): Dev => ({
      label: over.device_id,
      platform: 'ios',
      app_version: '1.0.0',
      principal: 'human:owner',
      scopes: ['owner'],
      created_at_ms: 1_700_000_000_000,
      last_seen_ms: 1_700_000_010_000,
      refresh_expires_at_ms: 1_702_592_000_000,
      revoked_at_ms: null,
      revoke_reason: null,
      current: false,
      ...over,
    });

    // Capability gating (strictly auth.device_tokens).
    assert.equal(settingsMod.hasDeviceAuthCapability(null), false);
    assert.equal(settingsMod.hasDeviceAuthCapability({}), false);
    assert.equal(settingsMod.hasDeviceAuthCapability({ capabilities: ['ops.dedupe_v1'], auth_modes: ['device_pair'] }), false);
    assert.equal(settingsMod.hasDeviceAuthCapability({ capabilities: ['ops.dedupe_v1', 'auth.device_tokens'] }), true);

    // Scope & caller permissions.
    assert.equal(settingsMod.primaryDeviceScope(['read_only']), 'read_only');
    assert.equal(settingsMod.primaryDeviceScope(['read_only', 'owner']), 'owner');
    const ownerSelf = mkDev({ device_id: 'dev_a', current: true, scopes: ['owner'], created_at_ms: 100 });
    const roSelf = mkDev({ device_id: 'dev_ro', current: true, scopes: ['read_only'], created_at_ms: 100 });
    const otherNew = mkDev({ device_id: 'dev_b', created_at_ms: 300 });
    const otherOld = mkDev({ device_id: 'dev_c', created_at_ms: 200 });
    const revoked = mkDev({ device_id: 'dev_r', created_at_ms: 999, revoked_at_ms: 1000, revoke_reason: 'revoked' });

    assert.equal(settingsMod.isReadOnlyDeviceCaller([]), false);
    assert.equal(settingsMod.isReadOnlyDeviceCaller([otherNew]), false);
    assert.equal(settingsMod.isReadOnlyDeviceCaller([ownerSelf, otherNew]), false);
    assert.equal(settingsMod.isReadOnlyDeviceCaller([roSelf, otherNew]), true);

    assert.equal(settingsMod.canRevokePairedDevice(otherNew, false), true);
    assert.equal(settingsMod.canRevokePairedDevice(otherNew, true), false);
    assert.equal(settingsMod.canRevokePairedDevice(roSelf, true), true);
    assert.equal(settingsMod.canRevokePairedDevice(revoked, false), false);

    assert.deepEqual(
      settingsMod.sortPairedDevices([revoked, otherOld, otherNew, ownerSelf]).map((d) => d.device_id),
      ['dev_a', 'dev_b', 'dev_c', 'dev_r'],
    );

    // Filter matching.
    const labeled = mkDev({ device_id: 'dev_px', label: 'Pixel 9', platform: 'android', scopes: ['read_only'] });
    assert.equal(settingsMod.matchesPairedDevicesFilter('', false, '', [labeled]), true);
    assert.equal(settingsMod.matchesPairedDevicesFilter('', true, '', [labeled]), false);
    assert.equal(settingsMod.matchesPairedDevicesFilter('', false, 'paired-devices', []), true);
    assert.equal(settingsMod.matchesPairedDevicesFilter('', false, 'devices', []), true);
    assert.equal(settingsMod.matchesPairedDevicesFilter('', false, 'general', []), true);
    assert.equal(settingsMod.matchesPairedDevicesFilter('', false, 'models', []), false);
    assert.equal(settingsMod.matchesPairedDevicesFilter('qr code', false, '', []), true);
    assert.equal(settingsMod.matchesPairedDevicesFilter('pixel', false, '', [labeled]), true);
    assert.equal(settingsMod.matchesPairedDevicesFilter('android', false, '', [labeled]), true);
    assert.equal(settingsMod.matchesPairedDevicesFilter('nonexistent-xyz', false, '', [labeled]), false);

    // Countdown & clock-skew-safe deadline.
    assert.equal(settingsMod.computePairingDeadlineMs({ expires_in: 300, expires_at_ms: 999 }, 10_000), 310_000);
    assert.equal(settingsMod.computePairingDeadlineMs({ expires_in: 0, expires_at_ms: 999_999 }, 10_000), 10_000);
    assert.equal(settingsMod.computePairingDeadlineMs({ expires_in: Number.NaN, expires_at_ms: 55_000 }, 10_000), 55_000);
    assert.equal(settingsMod.computePairingDeadlineMs({ expires_in: Number.NaN, expires_at_ms: Number.NaN }, 10_000), 10_000);
    assert.equal(settingsMod.formatPairingCountdown(-500), '0:00');
    assert.equal(settingsMod.formatPairingCountdown(1), '0:01');
    assert.equal(settingsMod.formatPairingCountdown(300_000), '5:00');
    assert.equal(settingsMod.formatPairingCountdown(3_600_000), '1:00:00');

    // ISO/IEC 18004 byte-mode ECC-M QR golden vectors (verified against python-qrcode) & bounds.
    const qrHash = (q: import('../index.ts').QrMatrix) =>
      createHash('sha256').update(Array.from(q.modules).join('')).digest('hex');
    const qHello = settingsMod.encodeQrMatrix('hello');
    assert.ok(qHello);
    assert.equal(qHello.version, 1);
    assert.equal(qHello.size, 21);
    assert.equal(qHello.mask, 0);
    assert.equal(qrHash(qHello), '99ccedcf0d82e92a63894c8b42e405a3ac50eafa33ee2ce68fa895813fdcb386');

    const pairUri =
      'impromptu://pair?v=1&url=https%3A%2F%2Fbox.example.ts.net%2Fimp&code=K7M4P9Q2abcdefghijklmn&iid=inst_9f4c2a1e8b7d4051a3c6e2f01948b7d2';
    const qPair = settingsMod.encodeQrMatrix(pairUri);
    assert.ok(qPair);
    assert.equal(qPair.version, 8);
    assert.equal(qPair.size, 49);
    assert.equal(qPair.mask, 2);
    assert.equal(qrHash(qPair), '18b02e3b3a816677f66845fa59183d5c4bfa9b6f194bea295566a3ccd50f8790');

    const pathD = settingsMod.qrMatrixToSvgPath(qPair, 4);
    let pathDark = 0;
    for (const m of pathD.matchAll(/M(\d+) (\d+)h(\d+)v1h-\3z/g)) {
      assert.ok(Number(m[1]) >= 4 && Number(m[2]) >= 4);
      pathDark += Number(m[3]);
    }
    const matrixDark = qPair.modules.reduce((acc, v) => acc + v, 0);
    assert.equal(pathDark, matrixDark);
    assert.equal(settingsMod.encodeQrMatrix(''), null);
    assert.equal(settingsMod.encodeQrMatrix('x'.repeat(450))?.version, 16);
    assert.equal(settingsMod.encodeQrMatrix('x'.repeat(451)), null);
    assert.equal(settingsMod.encodeQrMatrix('café-日本語')?.version, 2);

    // ImpClient-backed HTTP wrapper (subpath baseUrl, cache: no-store, URI sanitization, encoding, status).
    const calls: Array<{ url: string; method: string; cache: string | undefined; body: string | null }> = [];
    const jsonResp = (status: number, body: unknown) =>
      new Response(JSON.stringify(body), { status, headers: { 'content-type': 'application/json' } });
    let nextPairUri: unknown = pairUri;
    let revokeStatus = 200;
    const client = createImpClient({
      baseUrl: '/imp',
      fetch: async (input, init) => {
        const url = String(input);
        const method = init?.method ?? 'GET';
        calls.push({ url, method, cache: init?.cache, body: typeof init?.body === 'string' ? init.body : null });
        if (url === '/imp/api/hello') {
          return jsonResp(200, { instance_id: 'inst_1', auth_modes: ['device_pair'], capabilities: ['auth.device_tokens'] });
        }
        if (url === '/imp/api/auth/devices') {
          return jsonResp(200, { ok: true, devices: [labeled, { bad: true }] });
        }
        if (url === '/imp/api/auth/pair/start') {
          return jsonResp(200, {
            pairing_id: 'pair_1',
            code: 'K7M4-P9Q2',
            qr_code: 'K7M4P9Q2abcdefghijklmn',
            qr_uri: nextPairUri,
            instance_id: 'inst_1',
            principal: 'human:owner',
            scopes: ['read_only'],
            label: 'Tablet',
            expires_in: 300,
            expires_at_ms: 1_700_000_300_000,
          });
        }
        if (url.startsWith('/imp/api/auth/devices/') && method === 'DELETE') {
          if (revokeStatus !== 200) return jsonResp(revokeStatus, { ok: false, error: 'forbidden' });
          return jsonResp(200, { ok: true, device_id: 'dev/1', revoked: true, already_revoked: false });
        }
        return jsonResp(404, { ok: false, error: 'not found' });
      },
    });
    const backend = wb.createHttpWorkbenchBackend(client);
    const hello = await backend.settings.getHello!();
    assert.equal(settingsMod.hasDeviceAuthCapability(hello), true);
    const listed = await backend.settings.listDevices!();
    assert.equal(listed.length, 1);
    assert.equal(listed[0]?.device_id, 'dev_px');
    const offerOk = await backend.settings.startPairing!({ scope: 'read_only', label: '  Tablet  ' });
    assert.equal(offerOk.qr_uri, pairUri);
    for (const badUri of ['javascript:alert(1)', 'https://evil.example/pair', 'impromptu://pair?v=1 bad', 'impromptu://pair?v=1\n']) {
      nextPairUri = badUri;
      const offerBad = await backend.settings.startPairing!({ scope: 'owner' });
      assert.equal(offerBad.qr_uri, null, `must reject unsafe qr_uri: ${badUri}`);
    }
    const rev = await backend.settings.revokeDevice!('dev/1');
    assert.equal(rev.revoked, true);
    revokeStatus = 403;
    await assert.rejects(
      () => backend.settings.revokeDevice!('dev_other'),
      (err: unknown) => (err as { status?: number }).status === 403,
    );
    assert.ok(calls.every((c) => c.cache === 'no-store'));
    assert.equal(calls[2]?.body, JSON.stringify({ scope: 'read_only', label: 'Tablet' }));
    assert.equal(calls[7]?.url, '/imp/api/auth/devices/dev%2F1');

    // Static zero-persistence & no-bare-fetch hygiene in settings.ts.
    const settingsSrc = readFileSync(resolve(WB_UI, 'settings.ts'), 'utf8');
    assert.equal(/\b(?:localStorage|sessionStorage|indexedDB)\b/.test(settingsSrc), false, 'settings.ts must not touch browser storage');
    assert.equal(/(?<![.\w])fetch\s*\(/.test(settingsSrc), false, 'settings.ts must route HTTP calls through ImpClient');
  });

  it('28. Mobile M1.3a: mountWorkbenchSettings Paired Devices gating, preserveDom, read_only, revoke gate, pairing secret wipe & offline/error states (task-131)', async (t) => {
    const { signal } = await import('@imp/core/reactive');
    const { formatDate, formatRelativeTime } = await import('@imp/core/format');
    type Dev = import('../index.ts').PairedDeviceSummary;
    type Offer = import('../index.ts').PairStartOffer;
    type Listener = (ev: unknown) => void;

    const baseNow = 1_700_000_000_000;
    t.mock.timers.enable({ apis: ['setInterval', 'Date'], now: baseNow });
    const flush = async (): Promise<void> => {
      for (let i = 0; i < 8; i++) await Promise.resolve();
    };

    class FakeText {
      readonly nodeType = 3;
      data: string;
      parentNode: FakeEl | null = null;
      constructor(data: string) { this.data = data; }
      get textContent(): string { return this.data; }
      set textContent(v: string) { this.data = v; }
      remove(): void {
        if (!this.parentNode) return;
        this.parentNode.childNodes = this.parentNode.childNodes.filter((c) => c !== this);
        this.parentNode = null;
      }
    }
    type FakeNode = FakeEl | FakeText;
    class FakeEl {
      readonly nodeType = 1;
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      readonly listeners = new Map<string, Set<{ fn: Listener; once: boolean }>>();
      readonly classList = { add: (_c: string) => {}, remove: (_c: string) => {}, toggle: (_c: string) => false };
      readonly style = { setProperty: (_k: string, _v: string) => {} };
      childNodes: FakeNode[] = [];
      parentNode: FakeEl | null = null;
      className = '';
      id = '';
      type = '';
      size = '';
      variant = '';
      tone = '';
      kind = '';
      title = '';
      description = '';
      placeholder = '';
      value = '';
      confirmLabel = '';
      cancelLabel = '';
      reversibility = '';
      options: unknown[] = [];
      onConfirm: unknown = null;
      onCancel: unknown = null;
      hidden = false;
      disabled = false;
      loading = false;
      clearable = false;
      open = false;
      dismissed = false;
      clientHeight = 600;
      clientWidth = 800;
      scrollHeight = 600;
      scrollTop = 0;
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get isConnected(): boolean {
        let cur: FakeEl | null = this;
        while (cur) {
          if (cur === this.ownerDocument.body) return true;
          cur = cur.parentNode;
        }
        return false;
      }
      get children(): FakeEl[] { return this.childNodes.filter((n): n is FakeEl => n instanceof FakeEl); }
      get textContent(): string { return this.childNodes.map((n) => n.textContent).join(''); }
      set textContent(v: string) {
        for (const c of this.childNodes) c.parentNode = null;
        this.childNodes = v ? [new FakeText(v)] : [];
        for (const c of this.childNodes) c.parentNode = this;
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      append(...nodes: FakeNode[]): void {
        for (const n of nodes) {
          if (n.parentNode) n.remove();
          n.parentNode = this;
          this.childNodes.push(n);
        }
      }
      appendChild<T extends FakeNode>(n: T): T { this.append(n); return n; }
      insertBefore(n: FakeNode, ref: FakeNode | null): FakeNode {
        if (n === ref) return n;
        if (n.parentNode) n.remove();
        n.parentNode = this;
        if (!ref) { this.childNodes.push(n); return n; }
        const idx = this.childNodes.indexOf(ref);
        if (idx < 0) this.childNodes.push(n);
        else this.childNodes.splice(idx, 0, n);
        return n;
      }
      replaceChildren(...nodes: FakeNode[]): void {
        for (const c of this.childNodes) c.parentNode = null;
        this.childNodes = [];
        this.append(...nodes);
      }
      remove(): void {
        if (!this.parentNode) return;
        this.parentNode.childNodes = this.parentNode.childNodes.filter((c) => c !== this);
        this.parentNode = null;
      }
      contains(other: unknown): boolean {
        let cur = other instanceof FakeEl ? other : null;
        while (cur) {
          if (cur === this) return true;
          cur = cur.parentNode;
        }
        return false;
      }
      closest(_sel: string): FakeEl | null { return null; }
      querySelector(sel: string): FakeEl | null { return this.querySelectorAll(sel)[0] ?? null; }
      querySelectorAll(sel: string): FakeEl[] {
        const out: FakeEl[] = [];
        const match = (el: FakeEl): boolean => {
          if (sel === 'imp-select[open]') return el.tagName === 'IMP-SELECT' && el.open;
          if (sel === 'imp-toast') return el.tagName === 'IMP-TOAST';
          if (sel === '[data-imp-toast-region]') return el.hasAttribute('data-imp-toast-region');
          return false;
        };
        const walk = (el: FakeEl): void => {
          for (const c of el.children) {
            if (match(c)) out.push(c);
            walk(c);
          }
        };
        walk(this);
        return out;
      }
      addEventListener(type: string, fn: Listener, opts?: { once?: boolean; signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let set = this.listeners.get(type);
        if (!set) { set = new Set(); this.listeners.set(type, set); }
        const rec = { fn, once: Boolean(opts?.once) };
        set.add(rec);
        opts?.signal?.addEventListener('abort', () => set?.delete(rec), { once: true });
      }
      removeEventListener(type: string, fn: Listener): void {
        const set = this.listeners.get(type);
        if (!set) return;
        for (const rec of [...set]) if (rec.fn === fn) set.delete(rec);
      }
      dispatchEvent(ev: { type: string; detail?: unknown }): boolean {
        const set = this.listeners.get(ev.type);
        if (!set) return true;
        for (const rec of [...set]) {
          if (rec.once) set.delete(rec);
          rec.fn(ev);
        }
        return true;
      }
      click(): void { if (!this.disabled) this.dispatchEvent({ type: 'click' }); }
      focus(): void { this.ownerDocument.activeElement = this; }
      show(): void { this.open = true; }
      close(): void {
        if (!this.open) return;
        this.open = false;
        this.dispatchEvent({ type: 'imp-close', detail: { reason: 'programmatic' } });
      }
    }
    class FakeDoc {
      readonly documentElement = { dir: 'ltr', clientWidth: 1440, clientHeight: 900 };
      readonly body: FakeEl;
      readonly defaultView = {
        innerWidth: 1440,
        innerHeight: 900,
        navigator: { onLine: true },
        matchMedia: () => ({ matches: false }),
        getComputedStyle: () => ({ direction: 'ltr', getPropertyValue: () => '' }),
        addEventListener: () => {},
        removeEventListener: () => {},
      };
      activeElement: FakeEl | null = null;
      constructor() { this.body = new FakeEl('body', this); }
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
      createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(tag, this); }
      createTextNode(data: string): FakeText { return new FakeText(data); }
      addEventListener(): void {}
      removeEventListener(): void {}
      querySelector(sel: string): FakeEl | null { return this.body.querySelector(sel); }
      querySelectorAll(sel: string): FakeEl[] { return this.body.querySelectorAll(sel); }
    }
    const findAll = (root: FakeEl, pred: (el: FakeEl) => boolean): FakeEl[] => {
      const out: FakeEl[] = [];
      const walk = (el: FakeEl): void => {
        if (pred(el)) out.push(el);
        for (const c of el.children) walk(c);
      };
      walk(root);
      return out;
    };
    const byPart = (root: FakeEl, part: string): FakeEl | undefined =>
      findAll(root, (el) => el.dataset['part'] === part)[0];
    const byAction = (root: FakeEl, action: string): FakeEl | undefined =>
      findAll(root, (el) => el.dataset['action'] === action)[0];

    const mkSnap = (deviceAuth: boolean) =>
      makeSnapshot([{
        id: 'ui',
        title: 'UI',
        category: 'general',
        order: 1,
        fields: [makeField({
          path: 'ui.device_auth',
          key: 'device_auth',
          control: 'boolean',
          effectiveValue: deviceAuth,
          defaultValue: false,
          reload: 'restart',
          door: 'one-way',
        })],
      }]);
    const mkDev = (over: Partial<Dev> & { device_id: string }): Dev => ({
      label: over.device_id,
      platform: 'ios',
      app_version: '1.2.0',
      principal: 'human:owner',
      scopes: ['owner'],
      created_at_ms: baseNow - 60_000,
      last_seen_ms: baseNow - 5_000,
      refresh_expires_at_ms: baseNow + 2_592_000_000,
      revoked_at_ms: null,
      revoke_reason: null,
      current: false,
      ...over,
    });

    // (a) Disabled capability hides section with 0 listDevices calls; ui.device_auth=true shows restart notice.
    {
      const doc = new FakeDoc();
      const root = doc.createElement('div');
      doc.body.append(root);
      const ac = new AbortController();
      const snap = signal<import('../index.ts').SettingsSnapshot | null>(mkSnap(false));
      let listCalls = 0;
      settingsMod.mountWorkbenchSettings(root as unknown as HTMLElement, {
        api: {
          getSettings: async () => snap.peek()!,
          getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek()! }),
          requestRestart: async () => false,
          getHello: async () => ({ capabilities: ['ops.dedupe_v1'] }),
          listDevices: async () => { listCalls++; return []; },
        },
        snapshot: snap,
        query: signal(''),
        modifiedOnly: signal(false),
        section: signal(''),
        setQuery: () => {},
        setModifiedOnly: () => {},
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await flush();
      const sec = byPart(root, 'paired-devices')!;
      assert.equal(sec.hidden, true);
      assert.equal(listCalls, 0);

      snap.value = mkSnap(true);
      await flush();
      assert.equal(sec.hidden, false);
      assert.equal(byAction(sec, 'toggle-disclosure')!.getAttribute('aria-expanded'), 'false');
      assert.equal(byPart(sec, 'devices-notice'), undefined);
      byAction(sec, 'toggle-disclosure')!.click();
      assert.equal(byPart(sec, 'devices-notice')!.hidden, false);
      assert.match(byPart(sec, 'devices-notice')!.title, /Restart required/);
      assert.equal(listCalls, 0);
      assert.equal(byPart(root, 'offline-shell'), undefined);
      ac.abort();
    }

    // (a2) Native offlineShell section gates clearShellCache on online state and invokes it synchronously on click.
    {
      const doc = new FakeDoc();
      const root = doc.createElement('div');
      doc.body.append(root);
      const ac = new AbortController();
      const snap = signal<import('../index.ts').SettingsSnapshot | null>(mkSnap(false));
      const offline = signal(true);
      const warmState = signal<import('../index.ts').ShellWarmState>({ phase: 'ready', warmedUiVersion: 'v1' });
      let inClick = false;
      let syncCalls = 0;
      let failNext = true;
      settingsMod.mountWorkbenchSettings(root as unknown as HTMLElement, {
        api: {
          getSettings: async () => snap.peek()!,
          getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek()! }),
          requestRestart: async () => false,
        },
        snapshot: snap,
        query: signal(''),
        modifiedOnly: signal(false),
        section: signal(''),
        offline,
        offlineShell: {
          state: warmState,
          clearShellCache: () => {
            if (inClick) syncCalls += 1;
            if (failNext) {
              failNext = false;
              return Promise.reject(new Error('User gesture required'));
            }
            return Promise.resolve();
          },
        },
        setQuery: () => {},
        setModifiedOnly: () => {},
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await flush();
      const sec = byPart(root, 'offline-shell')!;
      assert.equal(byAction(sec, 'toggle-disclosure')!.getAttribute('aria-expanded'), 'false');
      assert.equal(byAction(sec, 'clear-shell-cache'), undefined);
      byAction(sec, 'toggle-disclosure')!.click();
      const clearBtn = byAction(sec, 'clear-shell-cache')!;
      const notice = byPart(sec, 'offline-shell-notice')!;
      assert.equal(sec.hidden, false);
      assert.equal(clearBtn.disabled, true);
      const fire = () => {
        inClick = true;
        clearBtn.dispatchEvent({ type: 'click', preventDefault() {} } as unknown as { type: string });
        inClick = false;
      };
      fire();
      assert.equal(syncCalls, 0);
      offline.value = false;
      await flush();
      assert.equal(clearBtn.disabled, false);
      fire();
      assert.equal(syncCalls, 1);
      await flush();
      assert.equal(notice.hidden, false);
      fire();
      assert.equal(syncCalls, 2);
      await flush();
      assert.equal(notice.hidden, true);
      ac.abort();
    }

    // (b) Enabled lifecycle: empty -> list + Intl timestamps -> preserveDom SSE -> pairing QR/countdown/expiry/consume/close -> revoke gate -> self-revoke.
    {
      const doc = new FakeDoc();
      const root = doc.createElement('div');
      doc.body.append(root);
      const ac = new AbortController();
      const snap = signal<import('../index.ts').SettingsSnapshot | null>(mkSnap(true));
      const secSig = signal('');
      const syncPhase = signal<import('../index.ts').SettingsSyncPhase>('live');
      const urlMutations: string[] = [];
      let serverDevices: Dev[] = [];
      let listCalls = 0;
      const startReqs: Array<import('../index.ts').PairStartRequest> = [];
      const revokedIds: string[] = [];
      let nextOffer: () => Promise<Offer> = async () => ({
        pairing_id: 'pair_1',
        code: 'k7m4p9q2',
        qr_code: 'secretqr12345678901234',
        qr_uri: 'impromptu://pair?v=1&url=https%3A%2F%2Fbox.example.ts.net&code=secretqr12345678901234&iid=inst_1',
        instance_id: 'inst_1',
        principal: 'human:owner',
        scopes: ['read_only'],
        label: 'Tablet',
        expires_in: 5,
        expires_at_ms: Date.now() + 5_000,
      });

      const mounted = settingsMod.mountWorkbenchSettings(root as unknown as HTMLElement, {
        api: {
          getSettings: async () => snap.peek()!,
          getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek()! }),
          requestRestart: async () => false,
          getHello: async () => ({ capabilities: ['auth.device_tokens'] }),
          listDevices: async () => { listCalls++; return serverDevices.map((d) => ({ ...d })); },
          startPairing: async (req) => { startReqs.push(req); return nextOffer(); },
          revokeDevice: async (id) => {
            revokedIds.push(id);
            serverDevices = serverDevices.map((d) =>
              d.device_id === id ? { ...d, revoked_at_ms: Date.now(), revoke_reason: 'revoked' } : d,
            );
            return { ok: true, device_id: id, revoked: true, already_revoked: false };
          },
        },
        snapshot: snap,
        query: signal(''),
        modifiedOnly: signal(false),
        section: secSig,
        syncPhase,
        setQuery: (q) => urlMutations.push(`q=${q}`),
        setModifiedOnly: (m) => urlMutations.push(`m=${m}`),
        setSection: (s) => urlMutations.push(`s=${s}`),
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await flush();

      const sec = byPart(root, 'paired-devices')!;
      assert.equal(sec.hidden, false);
      byAction(sec, 'toggle-disclosure')!.click();
      assert.equal(byPart(sec, 'devices-state')!.hidden, false);
      assert.equal(byPart(sec, 'devices-state')!.kind, 'empty');
      assert.equal(byAction(sec, 'pair-device')!.hidden, true);
      assert.equal(byAction(sec, 'pair-device-empty')!.hidden, false);

      // Deep-link section=paired-devices hides empty settings content pane.
      secSig.value = 'paired-devices';
      assert.equal(sec.hidden, false);
      assert.equal(byPart(root, 'sections')!.hidden, true);
      secSig.value = '';
      assert.equal(byPart(root, 'sections')!.hidden, false);

      // Populate active + current + revoked devices and verify rendering + Intl.DateTimeFormat output.
      serverDevices = [
        mkDev({ device_id: 'dev_rev', label: 'Old Phone', revoked_at_ms: baseNow - 1000, revoke_reason: 'refresh_token_reuse' }),
        mkDev({ device_id: 'dev_cur', label: 'My Phone', platform: 'ios', app_version: '1.2.0', current: true, scopes: ['owner'] }),
        mkDev({ device_id: 'dev_other', label: 'Desk Tablet', platform: 'android', app_version: null, scopes: ['read_only'] }),
      ];
      await mounted.refreshDevices();
      await flush();

      const listEl = byPart(sec, 'devices-list')!;
      assert.equal(listEl.hidden, false);
      assert.deepEqual(listEl.children.map((r) => r.dataset['deviceId']), ['dev_cur', 'dev_other', 'dev_rev']);
      const curRow = listEl.children[0]!;
      const otherRow = listEl.children[1]!;
      const revRow = listEl.children[2]!;
      const curRevokeBtn = byAction(curRow, 'revoke-device')!;
      assert.equal(byPart(curRow, 'device-current')!.hidden, false);
      assert.equal(byPart(curRow, 'device-scope')!.textContent, 'owner');
      assert.equal(byPart(curRow, 'device-platform')!.textContent, 'iOS v1.2.0');
      const createdTime = byPart(curRow, 'device-created')!.children[0]!;
      assert.equal(createdTime.textContent, formatDate(baseNow - 60_000, { style: 'medium' }));
      assert.equal(createdTime.getAttribute('datetime'), new Date(baseNow - 60_000).toISOString());
      assert.equal(byPart(otherRow, 'device-scope')!.textContent, 'read_only');
      assert.equal(byPart(otherRow, 'device-platform')!.textContent, 'Android');
      assert.equal(byPart(revRow, 'device-revoked')!.hidden, false);
      assert.match(byPart(revRow, 'device-revoked-at')!.textContent, /refresh token reuse detected/);
      assert.equal(byAction(revRow, 'revoke-device')!.hidden, true);
      assert.equal(byAction(sec, 'pair-device')!.hidden, false);

      // 1-click Pairing Mode auto-mints immediately; Options lets caller customize scope/label and re-mint.
      byAction(sec, 'pair-device')!.click();
      const dlg = findAll(doc.body, (el) => el.id === 'workbench-settings-pair-dialog')[0]!;
      assert.ok(dlg && dlg.open);
      assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'starting');
      await flush();
      assert.deepEqual(startReqs[0], { scope: 'owner' });
      assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'active');
      byAction(dlg, 'pair-options')!.click();
      assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'form');
      assert.equal(byPart(dlg, 'pair-code')!.textContent, '');
      byPart(dlg, 'pair-scope')!.value = 'read_only';
      byPart(dlg, 'pair-label')!.value = 'Tablet';
      byAction(dlg, 'pair-generate')!.click();
      await flush();

      assert.deepEqual(startReqs[1], { scope: 'read_only', label: 'Tablet' });
      assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'active');
      assert.equal(byPart(dlg, 'pair-secret')!.hasAttribute('data-imp-secret'), true);
      assert.equal(byPart(dlg, 'pair-code')!.textContent, 'K7M4-P9Q2');
      assert.match(byPart(dlg, 'pair-uri')!.textContent, /^impromptu:\/\/pair\?v=1/);
      const qrPath = findAll(byPart(dlg, 'pair-qr')!, (el) => el.tagName === 'PATH')[0]!;
      assert.ok((qrPath.getAttribute('d') ?? '').length > 100);
      assert.equal(byPart(dlg, 'pair-countdown')!.textContent, 'Expires in 0:05');
      assert.equal(byPart(dlg, 'pair-countdown')!.dataset['urgent'], 'true');

      // SSE snapshot update + silent device refresh preserve DOM node identity and open dialog.
      serverDevices = serverDevices.map((d) =>
        d.device_id === 'dev_cur' ? { ...d, last_seen_ms: baseNow + 2_000 } : d,
      );
      snap.value = mkSnap(true);
      await mounted.refreshDevices({ silent: true });
      await flush();
      assert.equal(byPart(root, 'paired-devices'), sec);
      assert.equal(listEl.children[0], curRow);
      assert.equal(byAction(curRow, 'revoke-device'), curRevokeBtn);
      assert.equal(byPart(curRow, 'device-last-seen')!.children[0]!.textContent, formatRelativeTime(baseNow + 2_000, { style: 'short' }));
      assert.equal(dlg.open, true);

      // Tick 1s -> countdown decrements; tick 4s -> TTL expires and wipes code/URI/QR.
      t.mock.timers.tick(1000);
      assert.equal(byPart(dlg, 'pair-countdown')!.textContent, 'Expires in 0:04');
      t.mock.timers.tick(4000);
      await flush();
      assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'expired');
      assert.equal(byPart(dlg, 'pair-code')!.textContent, '');
      assert.equal(byPart(dlg, 'pair-uri')!.textContent, '');
      assert.equal(qrPath.getAttribute('d'), '');
      assert.equal(byPart(dlg, 'pair-qr')!.children.length, 0);
      assert.match(byPart(dlg, 'pair-status')!.title, /expired/i);

      // 1-click Generate new QR -> consumed detection ignores pre-offer device, wipes on newly paired device.
      const offer2Start = Date.now();
      nextOffer = async () => ({
        pairing_id: 'pair_2',
        code: 'ABCD-2345',
        qr_code: 'secondqr12345678901234',
        qr_uri: 'impromptu://pair?v=1&url=https%3A%2F%2Fbox.example.ts.net&code=secondqr12345678901234',
        instance_id: 'inst_1',
        principal: 'human:owner',
        scopes: ['read_only'],
        label: 'Tablet',
        expires_in: 300,
        expires_at_ms: offer2Start + 300_000,
      });
      byAction(dlg, 'pair-new')!.click();
      await flush();
      assert.equal(byPart(dlg, 'pair-code')!.textContent, 'ABCD-2345');

      serverDevices.push(mkDev({ device_id: 'dev_stale', label: 'Earlier', scopes: ['read_only'], created_at_ms: offer2Start - 1000 }));
      await mounted.refreshDevices({ silent: true });
      assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'active');

      serverDevices.push(mkDev({ device_id: 'dev_new', label: 'Tablet', scopes: ['read_only'], created_at_ms: offer2Start + 500 }));
      t.mock.timers.tick(settingsMod.PAIR_POLL_INTERVAL_MS);
      await flush();
      assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'consumed');
      assert.equal(byPart(dlg, 'pair-code')!.textContent, '');
      assert.equal(byPart(dlg, 'pair-uri')!.textContent, '');
      assert.equal(byPart(dlg, 'pair-qr')!.children.length, 0);
      assert.match(byPart(dlg, 'pair-status')!.title, /Device paired/);

      // Already-expired offer (expires_in: 0) is never rendered; active offer wiped on closePairingDialog().
      nextOffer = async () => ({
        pairing_id: 'pair_3',
        code: 'DEAD-0000',
        qr_code: 'deadqr0000000000000000',
        qr_uri: 'impromptu://pair?v=1&url=https%3A%2F%2Fbox.example.ts.net&code=deadqr0000000000000000',
        instance_id: 'inst_1',
        principal: 'human:owner',
        scopes: ['owner'],
        label: null,
        expires_in: 0,
        expires_at_ms: Date.now() + 60_000,
      });
      byAction(dlg, 'pair-new')!.click();
      await flush();
      assert.equal(byPart(dlg, 'pair-body')!.dataset['pairState'], 'expired');
      assert.equal(byPart(dlg, 'pair-code')!.textContent, '');

      nextOffer = async () => ({
        pairing_id: 'pair_4',
        code: 'LIVE-9999',
        qr_code: 'liveqr9999999999999999',
        qr_uri: 'impromptu://pair?v=1&url=https%3A%2F%2Fbox.example.ts.net&code=liveqr9999999999999999',
        instance_id: 'inst_1',
        principal: 'human:owner',
        scopes: ['owner'],
        label: null,
        expires_in: 300,
        expires_at_ms: Date.now() + 300_000,
      });
      byAction(dlg, 'pair-new')!.click();
      await flush();
      assert.equal(byPart(dlg, 'pair-code')!.textContent, 'LIVE-9999');
      mounted.closePairingDialog();
      assert.equal(byPart(dlg, 'pair-code')!.textContent, '');
      assert.equal(byPart(dlg, 'pair-uri')!.textContent, '');
      assert.equal(dlg.parentNode, null);
      assert.deepEqual(urlMutations, []);

      // Offline after load retains rows, warns, and disables mutating actions; coming back live re-enables.
      syncPhase.value = 'offline';
      await flush();
      assert.equal(listEl.hidden, false);
      assert.equal(byPart(sec, 'devices-notice')!.title, 'Offline');
      assert.equal(byAction(sec, 'pair-device')!.disabled, true);
      assert.equal(byAction(otherRow, 'revoke-device')!.disabled, true);
      syncPhase.value = 'live';
      await flush();
      assert.equal(byAction(sec, 'pair-device')!.disabled, false);

      // One-way revoke confirmation gate: cancel -> no-op; confirm -> DELETE; self-revoke -> session notice, no re-list.
      const gate = findAll(root, (el) => el.id === 'workbench-settings-confirm')[0]!;
      byAction(otherRow, 'revoke-device')!.click();
      assert.equal(gate.open, true);
      assert.equal(gate.reversibility, 'one-way');
      assert.equal(gate.tone, 'danger');
      gate.open = false;
      gate.dispatchEvent({ type: 'imp-close', detail: { confirmed: false } });
      await flush();
      assert.deepEqual(revokedIds, []);

      byAction(otherRow, 'revoke-device')!.click();
      gate.open = false;
      gate.dispatchEvent({ type: 'imp-close', detail: { confirmed: true } });
      await flush();
      assert.deepEqual(revokedIds, ['dev_other']);
      assert.equal(otherRow.dataset['revoked'], 'true');

      const listsBeforeSelf = listCalls;
      curRevokeBtn.click();
      assert.match(gate.title, /Revoke this device/);
      gate.open = false;
      gate.dispatchEvent({ type: 'imp-close', detail: { confirmed: true } });
      await flush();
      assert.deepEqual(revokedIds, ['dev_other', 'dev_cur']);
      assert.equal(listCalls, listsBeforeSelf);
      assert.equal(byPart(sec, 'devices-notice')!.title, 'This device was revoked');
      assert.equal(byAction(sec, 'pair-device')!.hidden, true);
      ac.abort();
    }

    // (c) read_only caller (no pair-start, self-only revoke), all-revoked notice, 403 latch, offline/error initial states & abort wipe.
    {
      const doc = new FakeDoc();
      const root = doc.createElement('div');
      doc.body.append(root);
      const ac = new AbortController();
      const snap = signal<import('../index.ts').SettingsSnapshot | null>(mkSnap(true));
      const syncPhase = signal<import('../index.ts').SettingsSyncPhase>('offline');
      let listMode: 'err' | 'ro' | 'all_revoked' | 'owner_403' = 'err';
      let startMode: '403' | 'ok' = '403';

      const mounted = settingsMod.mountWorkbenchSettings(root as unknown as HTMLElement, {
        api: {
          getSettings: async () => snap.peek()!,
          getRawSettings: async () => ({ file: snap.peek()!.file, toml: '' }),
          patchSettings: async () => ({ ok: true, changedPaths: [], wrote: false, snapshot: snap.peek()! }),
          requestRestart: async () => false,
          getHello: async () => ({ capabilities: ['auth.device_tokens'] }),
          listDevices: async () => {
            if (listMode === 'err') throw Object.assign(new Error('storage down'), { status: 500 });
            if (listMode === 'ro') {
              return [
                mkDev({ device_id: 'dev_ro', label: 'Viewer', scopes: ['read_only'], current: true }),
                mkDev({ device_id: 'dev_peer', label: 'Peer', scopes: ['owner'], current: false }),
              ];
            }
            if (listMode === 'all_revoked') {
              return [mkDev({ device_id: 'dev_gone', label: 'Gone', revoked_at_ms: baseNow - 500 })];
            }
            return [mkDev({ device_id: 'dev_static', label: 'Static Peer', scopes: ['owner'], current: false })];
          },
          startPairing: async () => {
            if (startMode === '403') throw Object.assign(new Error('owner scope required'), { status: 403 });
            return {
              pairing_id: 'pair_ab',
              code: 'ABRT-1234',
              qr_code: 'abrtqr1234567890123456',
              qr_uri: 'impromptu://pair?v=1&url=https%3A%2F%2Fbox.example.ts.net&code=abrtqr1234567890123456',
              instance_id: 'inst_1',
              principal: 'human:owner',
              scopes: ['owner'],
              label: null,
              expires_in: 300,
              expires_at_ms: Date.now() + 300_000,
            };
          },
          revokeDevice: async (id) => ({ ok: true, device_id: id, revoked: true, already_revoked: false }),
        },
        snapshot: snap,
        query: signal(''),
        modifiedOnly: signal(false),
        section: signal(''),
        syncPhase,
        setQuery: () => {},
        setModifiedOnly: () => {},
        onSnapshotCommitted: () => {},
        signal: ac.signal,
      });
      await flush();
      const sec = byPart(root, 'paired-devices')!;
      assert.equal(sec.hidden, false);
      byAction(sec, 'toggle-disclosure')!.click();
      assert.equal(byPart(sec, 'devices-state')!.kind, 'offline');

      // Reconnect -> 500 error card -> Retry loads read_only caller view.
      syncPhase.value = 'live';
      await flush();
      assert.equal(byPart(sec, 'devices-state')!.kind, 'error');
      assert.equal(byAction(sec, 'retry-devices')!.hidden, false);

      listMode = 'ro';
      byAction(sec, 'retry-devices')!.click();
      await flush();
      assert.equal(byAction(sec, 'pair-device')!.hidden, true);
      assert.equal(byAction(sec, 'pair-device-empty')!.hidden, true);
      assert.match(byPart(sec, 'devices-notice')!.title, /Read-only/);
      const roRows = byPart(sec, 'devices-list')!.children;
      assert.equal(byAction(roRows[0]!, 'revoke-device')!.hidden, false);
      assert.equal(byAction(roRows[1]!, 'revoke-device')!.hidden, true);

      // All-revoked list shows calm notice and zero revoke buttons.
      listMode = 'all_revoked';
      await mounted.refreshDevices();
      await flush();
      assert.equal(byPart(sec, 'devices-notice')!.title, 'No active paired devices');
      assert.equal(byAction(byPart(sec, 'devices-list')!.children[0]!, 'revoke-device')!.hidden, true);

      // Abort signal clears an active pairing secret and removes dialog; 403 latches pairForbidden.
      listMode = 'owner_403';
      startMode = 'ok';
      await mounted.refreshDevices();
      byAction(sec, 'pair-device')!.click();
      const dlg1 = findAll(doc.body, (el) => el.id === 'workbench-settings-pair-dialog')[0]!;
      await flush();
      assert.equal(byPart(dlg1, 'pair-code')!.textContent, 'ABRT-1234');
      mounted.closePairingDialog();

      startMode = '403';
      byAction(sec, 'pair-device')!.click();
      const dlg2 = findAll(doc.body, (el) => el.id === 'workbench-settings-pair-dialog')[0]!;
      await flush();
      assert.match(byPart(dlg2, 'pair-status')!.title, /Permission denied/);
      assert.equal(byPart(dlg2, 'pair-form')!.hidden, false);
      assert.equal(byAction(sec, 'pair-device')!.hidden, true);
      ac.abort();
      assert.equal(dlg2.parentNode, null);
    }
  });

  it('Offline M1: offline_cache page/blob LRU, redaction, delete stripping, legacy migration, offline-safe refresh & sign-out wipe', async () => {
    const idbMod = await import('@imp/core/idb');
    const ocMod = await import('../offline_cache.ts');
    const mkStorage = () => {
      const m = new Map<string, string>();
      return {
        get length() { return m.size; },
        key: (i: number) => [...m.keys()][i] ?? null,
        getItem: (k: string) => m.get(k) ?? null,
        setItem: (k: string, v: string) => { m.set(k, String(v)); },
        removeItem: (k: string) => { m.delete(k); },
        clear: () => { m.clear(); },
      } as Storage;
    };

    // SHA-256 principalHash is 32 lowercase hex chars with zero raw handle leakage.
    const ph = ocMod.computePrincipalHash('alice@example.com', true);
    assert.match(ph, /^[0-9a-f]{32}$/);
    assert.notEqual(ph, ocMod.computePrincipalHash('bob', true));
    assert.equal(ocMod.computePrincipalHash('', false), ocMod.sha256HexSync('anon').slice(0, 32));

    // Settings redaction scrubs secret controls defensively.
    const redacted = ocMod.redactSettingsForCache({
      sections: [{
        id: 'auth',
        fields: [
          { path: 'auth.token', control: 'secret', effectiveValue: 's3cr3t', defaultValue: 'def' },
          { path: 'ui.theme', control: 'string', effectiveValue: 'dark' },
        ],
      }],
    });
    assert.equal(redacted.sections[0]!.fields[0]!.effectiveValue, '[REDACTED]');
    assert.equal(redacted.sections[0]!.fields[0]!.defaultValue, '[REDACTED]');
    assert.equal(redacted.sections[0]!.fields[1]!.effectiveValue, 'dark');

    // Page cache: per-scope cap, snap-last eviction, pinned exemption, markPagesStale, and stripDeletedNode.
    let now = 1_000;
    let online = true;
    const idb = idbMod.createIdbStorage({ instanceId: 'inst_wb', principalHash: ph, storeId: 'default', indexedDB: null });
    const created: string[] = [];
    const revoked: string[] = [];
    const pngId = 'a'.repeat(64);
    const svgId = 'b'.repeat(64);
    const cId = 'c'.repeat(64);
    const pinId = 'd'.repeat(64);
    const missId = 'e'.repeat(64);
    let blobFetches = 0;
    const cache = ocMod.createOfflineCache({
      idb,
      now: () => ++now,
      isOnline: () => online,
      maxPages: 4,
      maxPagesPerScope: 2,
      maxBlobs: 2,
      createObjectUrl: (b) => { const u = `blob:test/${created.length + 1}:${b.type}`; created.push(u); return u; },
      revokeObjectUrl: (u) => { revoked.push(u); },
      client: {
        fetch: async (input) => {
          blobFetches++;
          const url = String(input);
          if (url.endsWith(pngId)) return new Response(new Uint8Array([1, 2, 3]), { status: 200, headers: { 'content-type': 'image/png' } });
          if (url.endsWith(svgId)) return new Response('<svg/>', { status: 200, headers: { 'content-type': 'image/svg+xml' } });
          return new Response('x', { status: 200, headers: { 'content-type': 'image/png' } });
        },
      },
    });
    const scope = ocMod.feedChannelScopeKey('main');
    await cache.putPage({ key: ocMod.feedChannelPageKey('main', 75), scopeKey: scope, kind: 'feed', payload: { posts: [{ id: 'm1' }, { id: 'm2' }], edges: [{ src: 'm2', dst: 'node:m1', kind: 'reply_to' }] } });
    await cache.putPage({ key: ocMod.feedChannelPageKey('main', 75, { beforeTs: 10, beforeId: 'm1' }), scopeKey: scope, kind: 'feed', payload: { posts: [{ id: 'm0' }] } });
    await cache.putPage({ key: ocMod.feedChannelPageKey('main', 75, { beforeTs: 5, beforeId: 'm0' }), scopeKey: scope, kind: 'feed', payload: { posts: [{ id: 'm-1' }] } });
    assert.equal(await cache.getPage(ocMod.feedChannelPageKey('main', 75)), null, 'per-scope cap evicts oldest page');

    await cache.putPage({ key: ocMod.snapPageKey('mvp_plugins'), scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { enabled: [] } });
    await cache.putPage({ key: ocMod.snapPageKey('settings'), scopeKey: 'snap', kind: 'snap', payload: { sections: [] } });
    const headKey = ocMod.feedChannelPageKey('ops', 75);
    await cache.putPage({ key: headKey, scopeKey: ocMod.feedChannelScopeKey('ops'), kind: 'feed', payload: { posts: [{ id: 'del-me' }, { id: 'keep' }] } });
    assert.ok(await cache.getPage(ocMod.snapPageKey('mvp_plugins')));
    assert.ok(await cache.getPage(ocMod.snapPageKey('settings')), 'snap evicted after feed pages');
    assert.equal(await cache.stripDeletedNode('del-me'), 1);
    const opsHit = await cache.getPage<{ posts: Array<{ id: string }> }>(headKey);
    assert.deepEqual(opsHit?.payload.posts.map((p) => p.id), ['keep']);
    assert.ok((await cache.markPagesStale()) >= 2);
    assert.equal((await cache.getPage(headKey))?.stale, true);

    // At most 2 pinned versioned snap:mvp_plugins:<uiVersion> manifests are retained (live + staged).
    for (const v of ['v1', 'v2', 'v3']) {
      await cache.putPage({ key: ocMod.snapPageKey(`mvp_plugins:${v}`), scopeKey: 'snap', kind: 'snap', pinned: 1, payload: { ui_version: v, enabled: [] } });
    }
    assert.equal(await cache.getPage(ocMod.snapPageKey('mvp_plugins:v1')), null);
    assert.ok(await cache.getPage(ocMod.snapPageKey('mvp_plugins:v2')));
    assert.ok(await cache.getPage(ocMod.snapPageKey('mvp_plugins:v3')));
    assert.ok(await cache.getPage(ocMod.snapPageKey('mvp_plugins')));

    // Blob cache: ref-counted blob: URLs, SVG forced to octet-stream (safeInline=false), pinned exempt from LRU, E_OFFLINE_UNCACHED.
    await cache.putBlob(pinId, new Blob(['staged'], { type: 'image/png' }), { state: 'staged', pinned: 1, pinRefs: ['op:1'] });
    const l1 = await cache.acquireBlobUrl(pngId);
    const l2 = await cache.acquireBlobUrl(pngId);
    assert.equal(l1.url, l2.url);
    assert.equal(l1.safeInline, true);
    assert.equal(blobFetches, 1);
    l1.release();
    assert.equal(revoked.length, 0);
    l2.release();
    assert.equal(revoked.length, 1);

    const svgLease = await cache.acquireBlobUrl(svgId);
    assert.equal(svgLease.safeInline, false);
    assert.equal(svgLease.mime, 'application/octet-stream');
    svgLease.release();

    await cache.putBlob(cId, new Blob(['c'], { type: 'image/png' }), { mime: 'image/png' });
    assert.equal(await cache.getBlob(pngId), null, 'oldest unpinned blob evicted');
    assert.ok(await cache.getBlob(pinId), 'pinned staged blob exempt from LRU');

    online = false;
    const offHit = await cache.acquireBlobUrl(cId);
    assert.equal(offHit.safeInline, true);
    await assert.rejects(cache.acquireBlobUrl(missId), (e: unknown) => (e as { code?: string }).code === 'E_OFFLINE_UNCACHED');

    // Workbench IDB adapter: legacy imp.wb.local.v1 migration + lastTxSeq normalization (strips synthetic txOffset) + boot snapshot.
    const ls = mkStorage(), ss = mkStorage();
    ls.setItem('imp.wb.local.v1', JSON.stringify({ 'swarm.feed.lastReadSeq': 42, 'ui.density': 'compact' }));
    const adapter = ocMod.createWorkbenchIdbStateStorage({ idb, localStorage: ls, getActiveViewId: () => 'chat' });
    const d0 = await adapter.load('chat');
    assert.equal(d0.localPersisted['ui.density'], 'compact');
    assert.deepEqual(d0.localPersisted['swarm.read.v1'], { main: 42 });
    assert.equal(ls.getItem('imp.wb.local.v1'), null);
    await adapter.saveCheckpoint({
      meta: { storeId: 'default', storeUid: 'u1', schemaVersion: 2, lastSeq: 15, lastTxSeq: 99, updatedAt: 2000 },
      nodes: [{ id: 'm1', tags: ['message'], owner: 'human:a', body: { text: 'hi' }, version: 1, updated_at: 2000 }],
      rows: [],
      edges: [],
    });
    const d1 = await adapter.load('chat');
    assert.equal(d1.fromBootSnapshot, true);
    assert.equal(d1.meta?.lastTxSeq, 15);

    // Persisted legacy `PutEdge.kind: 'reply_to'` outbox entries canonicalize to `replies_to`
    // on both `load()` and `loadOutbox()`, keeping `body.reply_to` and `DeleteEdge` intact.
    await idb.saveOutbox([
      {
        clientOpId: 'op-legacy-failed',
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [{ NodeVersion: { id: 'm-leg-1', expected: 0 } }],
        ops: [
          { PutNode: { id: 'm-leg-1', tags: ['message'], body: { body: 'hi', reply_to: 'm1', thread_id: 'm1' } } },
          { PutEdge: { src: 'm-leg-1', dst: 'node:m1', kind: 'reply_to' } },
          { DeleteEdge: { src: 'm-leg-1', dst: 'node:m0', kind: 'reply_to' } },
        ],
        baseSnapshot: {},
        status: 'failed',
        attempts: 1,
        createdAt: 2100,
      },
      {
        clientOpId: 'op-legacy-queued-retried',
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [],
        ops: [{ PutEdge: { src: 'm-leg-2', dst: 'node:m1', kind: ' REPLY_TO ' } }],
        baseSnapshot: {},
        status: 'queued',
        attempts: 1,
        createdAt: 2200,
      },
      {
        clientOpId: 'op-legacy-queued-fresh',
        storeId: 'default',
        door: 'two-way',
        dependsOn: [],
        preconditions: [],
        ops: [{ PutEdge: { src: 'm-leg-3', dst: 'node:m1', kind: 'reply_to' } }],
        baseSnapshot: {},
        status: 'queued',
        attempts: 0,
        createdAt: 2300,
      },
    ]);
    for (const loaded of [(await adapter.load('chat')).outbox, await adapter.loadOutbox!()]) {
      assert.equal(loaded.length, 3);
      assert.deepEqual(loaded[0]!.ops, [
        { PutNode: { id: 'm-leg-1', tags: ['message'], body: { body: 'hi', reply_to: 'm1', thread_id: 'm1' } } },
        { PutEdge: { src: 'm-leg-1', dst: 'node:m1', kind: 'replies_to' } },
        { DeleteEdge: { src: 'm-leg-1', dst: 'node:m0', kind: 'reply_to' } },
      ]);
      assert.equal(loaded[0]!.needsProbe, undefined);
      assert.deepEqual(loaded[1]!.ops, [{ PutEdge: { src: 'm-leg-2', dst: 'node:m1', kind: 'replies_to' } }]);
      assert.equal(loaded[1]!.needsProbe, true);
      assert.deepEqual(loaded[2]!.ops, [{ PutEdge: { src: 'm-leg-3', dst: 'node:m1', kind: 'replies_to' } }]);
      assert.equal(loaded[2]!.needsProbe, undefined);
    }
    await idb.saveOutbox([]);

    // Offline-safe Refresh never deletes SW caches; online staged Refresh activates staged version.
    const deletedCaches: string[] = [];
    const activated: string[] = [];
    let offlineCalls = 0;
    let reloads = 0;
    const fakeCs = {
      keys: async () => ['imp-sw-v2:inst_wb:ver:v1', 'imp-sw-v2:inst_other:ver:v1', 'imp-sw-v1:old'],
      delete: async (k: string) => { deletedCaches.push(k); return true; },
    } as unknown as CacheStorage;
    await shellMod.clearSwCachesAndReload({
      caches: fakeCs,
      offline: true,
      onOffline: () => { offlineCalls++; },
      reload: () => { reloads++; },
      instanceId: 'inst_wb',
    });
    assert.equal(offlineCalls, 1);
    assert.equal(reloads, 0);
    assert.deepEqual(deletedCaches, []);

    await shellMod.clearSwCachesAndReload({
      caches: fakeCs,
      stagedVersion: 'v2',
      activateVersion: async (v) => { activated.push(v); },
      reload: () => { reloads++; },
      instanceId: 'inst_wb',
    });
    assert.deepEqual(activated, ['v2']);
    assert.equal(reloads, 1);
    assert.deepEqual(deletedCaches, ['imp-sw-v1:old']);

    // Atomic sign-out wipes only inst_wb storage/SW caches, revokes active blob URLs, and succeeds offline.
    deletedCaches.length = 0;
    ocMod.writeBootSession(ls, 'inst_wb', { principalHash: ph, userName: 'alice', storeId: 'default', schemaVersion: 2, uiVersion: 'v1', authRequired: true, bootUrl: '/plugin-assets/workbench/0000000000000000/ui/dist/boot.js' });
    ls.setItem('imp.wb.v2:inst_other:session', '{"keep":true}');
    ss.setItem('imp.wb.v2:inst_other:k', '1');
    let fenced = false;
    await ocMod.performInstanceSignOut({
      instanceId: 'inst_wb',
      indexedDB: null,
      localStorage: ls,
      sessionStorage: ss,
      serviceWorker: null,
      caches: fakeCs,
      offlineCache: cache,
      onFenceAndClear: () => { fenced = true; },
      logoutFetch: async () => { throw new TypeError('offline'); },
    });
    assert.equal(fenced, true);
    assert.ok(revoked.includes(offHit.url));
    assert.equal(ocMod.readBootSession(ls, 'inst_wb'), null);
    assert.equal(ls.getItem('imp.wb.v2:inst_other:session'), '{"keep":true}');
    assert.equal(ss.getItem('imp.wb.v2:inst_other:k'), '1');
    assert.deepEqual(deletedCaches.sort(), ['imp-sw-v1:old', 'imp-sw-v2:inst_wb:ver:v1']);
    idb.close();

    // Version-coherent static-shell loader refuses mixed-version offline plugin imports (specs/offline.md).
    const sbMod = await import('../../../../clients/web/shell/shell_boot.ts');
    const v1Boot = '/imp/plugin-assets/workbench/1111111111111111/ui/dist/boot.js';
    const v2Boot = '/imp/plugin-assets/workbench/2222222222222222/ui/dist/boot.js';
    const v1Mf = { ui_version: 'v1', asset_manifest_hash: 'h1', enabled: [{ name: 'workbench', bootUrl: v1Boot }] };
    const v2Mf = { ui_version: 'v2', asset_manifest_hash: 'h2', enabled: [{ name: 'workbench', bootUrl: v2Boot }] };
    const hitV2 = sbMod.resolveCachedShellBoot({
      versionedManifest: v2Mf,
      fallbackManifest: v1Mf,
      session: { uiVersion: 'v1', bootUrl: v1Boot },
      shellUiVersion: 'v2',
      shellManifestHash: 'h2',
      origin: 'https://lab.example.com',
      basePath: '/imp',
    });
    assert.equal(hitV2.bootUrl, v2Boot);
    assert.equal(hitV2.manifest, v2Mf);
    assert.equal(hitV2.mismatch, false);
    const badVer = sbMod.resolveCachedShellBoot({
      versionedManifest: null,
      fallbackManifest: v1Mf,
      session: { uiVersion: 'v1', bootUrl: v1Boot },
      shellUiVersion: 'v2',
      shellManifestHash: 'h2',
      origin: 'https://lab.example.com',
      basePath: '/imp',
    });
    assert.equal(badVer.bootUrl, '');
    assert.equal(badVer.manifest, null);
    assert.equal(badVer.mismatch, true);
    const badHash = sbMod.resolveCachedShellBoot({
      versionedManifest: { ...v2Mf, asset_manifest_hash: 'stale' },
      fallbackManifest: null,
      session: null,
      shellUiVersion: 'v2',
      shellManifestHash: 'h2',
      origin: 'https://lab.example.com',
      basePath: '/imp',
    });
    assert.equal(badHash.bootUrl, '');
    assert.equal(badHash.manifest, null);
    assert.equal(badHash.mismatch, true);
  });

  it('task-142: keeps exact agent node.id over generic body.name and parses dotted/UUID mentions', async () => {
    const uuidPm = 'pm-01a29bbc-c311-728e-82ac-3c5eadad9c14';
    assert.deepEqual(
      wb.extractMentions(`Ping @lead-f-2db5ef, @${uuidPm}. and @worker.v2_1-a3!`),
      ['lead-f-2db5ef', uuidPm, 'worker.v2_1-a3'],
    );
    const fakeFetch = (async () => new Response(JSON.stringify({
      Snapshot: {
        results: [{
          Nodes: [
            { id: 'agent:lead-f-2db5ef', tags: ['actor', 'agent', 'role:lead'], body: { name: 'lead', meta: { status: 'working' } } },
            { id: `agent:${uuidPm}`, tags: ['actor', 'agent', 'role:pm'], body: { name: 'pm', meta: { status: 'working' } } },
          ],
        }],
      },
    }), { status: 200, headers: { 'content-type': 'application/json' } })) as unknown as typeof fetch;
    const boot = await wb.createHttpWorkbenchBackend(fakeFetch).fetchBootstrap({ includeMessages: false });
    assert.deepEqual(boot.mentions.filter((m) => m.kind === 'agent').map((m) => m.id), ['lead-f-2db5ef', uuidPm]);
  });

  it('task-181: preserves isolated per-view & per-channel filters across nav, detail, reload, deep links, clear & wipe', async () => {
    const { createState } = await import('../../../../clients/web/core/state.ts');
    const { createMemoryTransport } = await import('../../../../clients/web/core/transports/memory.ts');
    const { onCrossTabPurge, purgeAll } = await import('../../../../clients/web/core/idb.ts');
    const backing = new Map<string, string>();
    const fakeStorage = {
      getItem: (k: string) => backing.get(k) ?? null,
      setItem: (k: string, v: string) => { backing.set(k, v); },
      removeItem: (k: string) => { backing.delete(k); },
    };
    const same = (a: import('../index.ts').WorkbenchParams, b: import('../index.ts').WorkbenchParams): boolean => {
      const keys = new Set([...Object.keys(a), ...Object.keys(b)]);
      for (const k of keys) {
        if ((a[k] ?? '') !== (b[k] ?? '')) return false;
      }
      return true;
    };

    const openSession = (opts: {
      search?: string;
      instanceId?: string;
      principal?: string;
      storeUid?: string;
    } = {}) => {
      let principal = opts.principal ?? 'alice';
      const writes: Array<{ mode: 'push' | 'replace'; qs: string }> = [];
      const baseUrl = wb.createMemoryUrlDriver(opts.search ?? '');
      const url: import('../index.ts').WorkbenchUrlDriver = {
        read: () => baseUrl.read(),
        write(p, mode) {
          writes.push({ mode, qs: p.toString() });
          baseUrl.write(p, mode);
        },
        subscribe: (fn, sig) => baseUrl.subscribe(fn, sig),
        href: () => baseUrl.href(),
      };
      const initialSearch = url.read();
      let current = wb.parseWorkbenchParams(initialSearch, TEST_PAGES);
      const navStack: Array<import('../index.ts').WorkbenchParams> = [];
      const ac = new AbortController();
      let clearFn: (() => void) | null = null;
      const state = createState({
        storeId: 'default',
        transport: createMemoryTransport({ storeId: 'default', storeUid: opts.storeUid ?? 'uid-1' }),
        storage: wb.createWorkbenchLocalStateStorage(fakeStorage),
        channelFactory: null,
        url: null,
        onPurge: () => { clearFn?.(); },
      });
      const store = wb.createWorkbenchViewFilterStore({
        state,
        instanceId: opts.instanceId ?? 'inst-a',
        getPrincipal: () => principal,
        pages: TEST_PAGES,
      });
      store.resolveInitial(current, initialSearch);
      const applySilent = (next: import('../index.ts').WorkbenchParams | null): void => {
        if (!next || same(current, next)) return;
        current = next;
        url.write(wb.serializeWorkbenchParams(url.read(), next, TEST_PAGES), 'replace');
      };
      clearFn = () => {
        store.clearAll();
        applySilent(wb.stripWorkbenchViewFilters(current, TEST_PAGES));
      };
      onCrossTabPurge((dbName) => {
        if (dbName === null && !ac.signal.aborted) clearFn?.();
      }, ac.signal);
      const apply = (
        patch: Partial<import('../index.ts').WorkbenchParams>,
        mode: 'push' | 'replace' = 'push',
        resetDetail = false,
      ): void => {
        const tr = store.resolveTransition(current, patch, { resetDetail });
        if (same(current, tr.next)) {
          if (tr.explicitFilter) store.commit(tr.next, tr);
          return;
        }
        if (mode === 'push') navStack.push(current);
        store.commit(tr.next, tr);
        current = tr.next;
        url.write(wb.serializeWorkbenchParams(url.read(), tr.next, TEST_PAGES), mode);
      };
      return {
        state,
        store,
        writes,
        get current() { return current; },
        get qs() { return url.read().toString(); },
        async ready() {
          await state.ready;
          applySilent(store.hydrate(current));
          if (opts.storeUid !== undefined) applySilent(store.bindStoreUid(opts.storeUid, current));
        },
        setParams: (patch: Partial<import('../index.ts').WorkbenchParams>, mode: 'push' | 'replace' = 'push') =>
          apply(patch, mode, false),
        navigateView: (
          view: import('../index.ts').WorkbenchViewId,
          extra?: Partial<import('../index.ts').WorkbenchParams>,
          mode: 'push' | 'replace' = 'push',
        ) => apply({ ...extra, view }, mode, !extra),
        goBack() {
          const prev = navStack.pop();
          if (prev) {
            store.record(prev);
            current = prev;
            url.write(wb.serializeWorkbenchParams(url.read(), prev, TEST_PAGES), 'push');
            return;
          }
          if (current.view === 'agents' && current.human) {
            apply({ view: 'chat', agent: '', human: '', focus: '' }, 'push', true);
          }
        },
        popstate(search: string) {
          const parsed = wb.parseWorkbenchParams(new URLSearchParams(search), TEST_PAGES);
          store.record(parsed);
          current = parsed;
          baseUrl.write(new URLSearchParams(search), 'replace');
        },
        setPrincipal(next: string) {
          principal = next;
          applySilent(store.syncPrincipal(current));
        },
        bindUid(uid: string) {
          applySilent(store.bindStoreUid(uid, current));
        },
        clear: () => clearFn?.(),
        close() {
          ac.abort();
          state.dispose();
        },
      };
    };

    // 1. Cross-view round-trip (Chat <-> Tasks <-> Agents <-> Flywheel <-> Settings <-> Quota)
    //    with strict isolation, single pushState per switch, and no-op repeat tab click.
    const s1 = openSession({ storeUid: 'uid-1' });
    await s1.ready();
    assert.equal(s1.writes.length, 0, 'clean bare boot must not rewrite URL');

    s1.setParams({ filter: 'unread,working', q: '@lead' }, 'replace');
    s1.navigateView('tasks');
    assert.equal(s1.current.q, '');
    assert.equal(s1.current.filter, '');
    assert.equal(s1.current.status, 'all');
    s1.setParams({ tab: 'global', scope: 'area:ui', status: 'in_progress', q: 'router' }, 'replace');

    // Kept-alive widget param isolation: Tasks status='in_progress' never reaches swarm.agents,
    // while hidden tasks.board / flywheel.dashboard keep their own remembered filters.
    const agentsWhileOnTasks = s1.store.projectWidgetParams(s1.current, 'swarm.agents', 'alice');
    assert.equal(agentsWhileOnTasks['view'], 'tasks');
    assert.equal(agentsWhileOnTasks['status'], undefined);
    assert.equal(agentsWhileOnTasks['q'], undefined);
    assert.equal(agentsWhileOnTasks['selfId'], 'alice');

    s1.navigateView('agents');
    assert.equal(s1.current.q, '');
    assert.equal(s1.current.status, 'all');
    assert.equal(s1.current.scope, '');
    s1.setParams({ status: 'working', q: 'builder' }, 'replace');

    const tasksWhileOnAgents = s1.store.projectWidgetParams(s1.current, 'tasks.board', 'alice');
    assert.equal(tasksWhileOnAgents['view'], 'agents');
    assert.equal(tasksWhileOnAgents['status'], 'in_progress');
    assert.equal(tasksWhileOnAgents['scope'], 'area:ui');
    assert.equal(tasksWhileOnAgents['q'], 'router');
    assert.equal(tasksWhileOnAgents['tab'], 'global');

    s1.navigateView('flywheel');
    s1.setParams({ window: '4d', executor: 'alpha', source: 'github' }, 'replace');
    s1.navigateView('settings');
    assert.equal(s1.current.window, '');
    s1.setParams({ q: 'theme', modified: '1' }, 'replace');

    // Quota remembers only `window` so bare `navigateView('quota')` preserves default-Slots landing.
    s1.navigateView('quota', { tab: 'models', q: 'alpha-pro', window: '24h' });
    s1.navigateView('quota');
    assert.equal(s1.current.tab, '');
    assert.equal(s1.current.q, '');
    assert.equal(s1.current.window, '24h');

    const pushesBefore = s1.writes.filter((w) => w.mode === 'push').length;
    s1.navigateView('chat');
    assert.equal(s1.current.filter, 'unread,working');
    assert.equal(s1.current.q, '@lead');
    assert.equal(s1.current.status ?? '', '');
    assert.equal(s1.current.window ?? '', '');
    assert.equal(s1.current.modified ?? '', '');
    assert.equal(s1.writes.filter((w) => w.mode === 'push').length, pushesBefore + 1);
    // Repeat bare Chat tab click while already on filtered Chat root pushes zero duplicate entries.
    s1.navigateView('chat');
    assert.equal(s1.writes.filter((w) => w.mode === 'push').length, pushesBefore + 1);

    s1.navigateView('tasks');
    assert.deepEqual(
      { tab: s1.current.tab, scope: s1.current.scope, status: s1.current.status, q: s1.current.q, filter: s1.current.filter },
      { tab: 'global', scope: 'area:ui', status: 'in_progress', q: 'router', filter: '' },
    );
    assert.equal(s1.writes.filter((w) => w.mode === 'push').length, pushesBefore + 2);

    // 2. Detail drill-in & return (thread, task detail, @agent profile, cross-view setParams openThread).
    s1.setParams({ task: 'task-42' });
    assert.equal(s1.current.status, 'in_progress');
    s1.navigateView('tasks'); // bare tab tap closes detail while keeping filter
    assert.equal(s1.current.task, '');
    assert.equal(s1.current.status, 'in_progress');
    assert.equal(s1.current.q, 'router');
    // Direct cross-view setParams (openThread/jumpToChat) must not leak Tasks filters into Chat.
    s1.setParams({ view: 'chat', thread: 'msg-9' });
    assert.equal(s1.current.thread, 'msg-9');
    assert.equal(s1.current.filter, 'unread,working');
    assert.equal(s1.current.q, '@lead');
    assert.equal(s1.current.status ?? '', '');
    s1.navigateView('chat');
    assert.equal(s1.current.thread, '');
    assert.equal(s1.current.filter, 'unread,working');
    // Following @agent link preserves both Chat's and Agents' filters.
    s1.navigateView('agents', { agent: 'lead', human: '', focus: '' });
    assert.equal(s1.current.agent, 'lead');
    assert.equal(s1.current.status, 'working');
    assert.equal(s1.current.q, 'builder');
    s1.setParams({ agent: '', human: '', focus: '' });
    assert.equal(s1.current.q, 'builder');
    s1.goBack();
    s1.goBack();
    assert.equal(s1.current.view, 'chat');
    assert.equal(s1.current.filter, 'unread,working');

    // 3. Per-channel Chat switch & return (main -> imp::flywheel -> main).
    s1.setParams({ view: 'chat', channel: 'imp::flywheel', thread: '' });
    assert.equal(s1.current.filter, '');
    assert.equal(s1.current.q, '');
    s1.setParams({ filter: 'working' }, 'replace');
    s1.setParams({ channel: '', thread: '' });
    assert.equal(s1.current.filter, 'unread,working');
    assert.equal(s1.current.q, '@lead');
    s1.setParams({ channel: 'imp::flywheel', thread: '' });
    assert.equal(s1.current.filter, 'working');
    assert.equal(s1.current.q, '');
    // Toggle off last shortcut on imp::flywheel -> stays cleared without affecting main.
    s1.setParams({ filter: '' }, 'replace');
    s1.setParams({ channel: 'main', thread: '' });
    assert.equal(s1.current.filter, 'unread,working');
    s1.setParams({ channel: 'imp::flywheel', thread: '' });
    assert.equal(s1.current.filter, '');
    s1.close();

    // 4. Reload on bare `/` restores main Chat filter via `replace` (0 pushState), plus sibling views.
    const s2 = openSession({ search: '', storeUid: 'uid-1' });
    await s2.ready();
    assert.equal(s2.current.filter, 'unread,working');
    assert.equal(s2.current.q, '@lead');
    assert.deepEqual(s2.writes.map((w) => w.mode), ['replace']);
    s2.navigateView('flywheel');
    assert.deepEqual(
      { window: s2.current.window, executor: s2.current.executor, source: s2.current.source },
      { window: '4d', executor: 'alpha', source: 'github' },
    );
    s2.navigateView('settings');
    assert.equal(s2.current.q, 'theme');
    assert.equal(s2.current.modified, '1');
    s2.close();

    // 5. Explicit deep link on boot replaces ONLY that view's filter (preserving exact URL & sibling views).
    const s3 = openSession({ search: '?view=chat&channel=main&thread=msg-42&q=alpha', storeUid: 'uid-1' });
    await s3.ready();
    assert.equal(s3.writes.length, 0, 'explicit deep-link boot must not rewrite URL');
    assert.equal(s3.current.q, 'alpha');
    assert.equal(s3.current.filter, '');
    assert.ok(s3.qs.includes('channel=main'));
    // Cross-view deep link replaces prior Agents status+q instead of merging stale status.
    s3.navigateView('agents', { q: 'model:sonnet' });
    assert.equal(s3.current.status, 'all');
    assert.equal(s3.current.q, 'model:sonnet');
    // Sibling Tasks filter survived the pre-hydrate Chat deep link.
    s3.navigateView('tasks');
    assert.equal(s3.current.status, 'in_progress');
    // Browser Back/Forward (popstate) respects exact history entry without writing history.
    const writesBeforePop = s3.writes.length;
    s3.popstate('?view=tasks');
    assert.equal(s3.writes.length, writesBeforePop);
    assert.equal(s3.current.status, 'all');
    assert.deepEqual(s3.store.get('tasks'), {});
    s3.popstate('?view=tasks&tab=attention');
    assert.equal(s3.writes.length, writesBeforePop);
    assert.deepEqual(s3.store.get('tasks'), { tab: 'attention' });
    // Explicit clear on Chat stays cleared across view switches & reload; whitespace-only q is not persisted.
    s3.navigateView('chat');
    assert.equal(s3.current.q, 'alpha');
    s3.setParams({ q: '   ', filter: '' }, 'replace');
    assert.deepEqual(s3.store.get('chat'), {});
    s3.navigateView('tasks');
    s3.navigateView('chat');
    assert.equal(s3.current.q, '');
    assert.equal(s3.current.filter, '');
    // Cold human-profile back fallback isolates Agents filter from Chat.
    s3.close();

    const sHuman = openSession({ search: '?view=agents&human=bob', storeUid: 'uid-1' });
    await sHuman.ready();
    assert.equal(sHuman.current.q, 'model:sonnet');
    sHuman.goBack();
    assert.equal(sHuman.current.view, 'chat');
    assert.equal(sHuman.current.q, '');
    sHuman.close();

    // 6. Principal, instance & storeUid isolation + late anon -> principal hydration.
    const sBob = openSession({ principal: 'bob', instanceId: 'inst-a', storeUid: 'uid-1' });
    await sBob.ready();
    sBob.navigateView('tasks');
    assert.equal(sBob.current.tab, '', 'bob must not see alice persisted tasks filter');
    sBob.setParams({ status: 'blocked' }, 'replace');
    sBob.close();

    const sOtherInst = openSession({ principal: 'alice', instanceId: 'inst-b', storeUid: 'uid-1' });
    await sOtherInst.ready();
    sOtherInst.navigateView('tasks');
    assert.equal(sOtherInst.current.tab, '', 'inst-b must not see inst-a persisted tasks filter');
    sOtherInst.close();

    const sAnon = openSession({ search: '?view=chat&filter=unread', principal: '', instanceId: 'inst-a', storeUid: 'uid-1' });
    await sAnon.ready();
    sAnon.setPrincipal('carol');
    sAnon.navigateView('tasks');
    assert.equal(sAnon.current.tab, '');
    sAnon.navigateView('chat');
    assert.equal(sAnon.current.filter, 'unread', 'explicit boot filter carries from anon to resolved principal');
    // storeUid rotation drops stale auto-restored & active filters for carol.
    sAnon.bindUid('uid-2');
    assert.equal(sAnon.current.filter, '');
    assert.deepEqual(sAnon.store.get('chat'), {});
    sAnon.close();

    // Cold boot against a rotated storeUid strips auto-restored filter from alice without touching bob.
    const sRotated = openSession({ search: '?view=tasks', principal: 'alice', instanceId: 'inst-a', storeUid: 'uid-9' });
    await sRotated.ready();
    assert.equal(sRotated.current.tab, '');
    assert.deepEqual(sRotated.store.get('tasks'), {});
    sRotated.close();

    // 7. Sign-out / auth-expiry, cross-tab purgeAll, state.purgeAll & clearing last entry remove storage.
    const sAuth = openSession({ search: '?view=tasks', principal: 'bob', instanceId: 'inst-a', storeUid: 'uid-1' });
    await sAuth.ready();
    assert.equal(sAuth.current.status, 'blocked');
    const authAc = new AbortController();
    const order: string[] = [];
    const onAuth = wb.createAuthRequiredHandler({
      signal: authAc.signal,
      fetchFn: (async () => new Response('{}', { status: 401 })) as typeof fetch,
      resumeAuth: () => {},
      onAuthExpired: () => { order.push('expired'); sAuth.clear(); },
      reload: () => { order.push('reload'); },
    });
    onAuth();
    await new Promise<void>((r) => setTimeout(r, 15));
    authAc.abort();
    assert.deepEqual(order, ['expired', 'reload']);
    assert.equal(sAuth.current.status, 'all');
    assert.equal(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY), false, 'auth expiry removes persisted filter storage');

    // Cross-tab idb purgeAll() clears in-memory, URL, and persisted filters.
    sAuth.setParams({ status: 'done' }, 'replace');
    assert.equal(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY), true);
    await purgeAll({ indexedDB: null, clearLocal: false, clearSession: false });
    assert.equal(sAuth.current.status, 'all');
    assert.equal(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY), false);

    // state.purgeAll() clears in-memory, URL, and persisted filters.
    sAuth.setParams({ q: 'wipe-me' }, 'replace');
    assert.equal(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY), true);
    await sAuth.state.purgeAll();
    assert.equal(sAuth.current.q, '');
    assert.equal(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY), false);
    sAuth.close();

    // 8. Malformed / proto-key persisted payload is ignored safely and explicit empty clear deletes storage.
    backing.set(
      wb.WORKBENCH_LOCAL_STORAGE_KEY,
      JSON.stringify({
        [wb.WORKBENCH_VIEW_FILTERS_KEY]: {
          v: 1,
          s: {
            'inst-a:alice': {
              b: {
                chat: { q: 'ok', filter: 'unread', status: 'leaked' },
                agents: { status: 'all' },
                'chat:main': { q: 'bad-canonical' },
                constructor: { q: 'bad' },
              },
            },
          },
        },
      }),
    );
    const sClean = openSession({ search: '?view=chat&q=', principal: 'alice', instanceId: 'inst-a' });
    await sClean.ready();
    assert.equal(sClean.current.q, '');
    assert.equal(sClean.current.filter, '');
    assert.equal(backing.has(wb.WORKBENCH_LOCAL_STORAGE_KEY), false);
    // Default/oversized param values are never persisted; external state.local clear syncs immediately without resurrection.
    sClean.navigateView('agents', { status: 'all' });
    assert.deepEqual(sClean.store.get('agents'), {});
    sClean.navigateView('agents', { status: 'x'.repeat(200) });
    assert.deepEqual(sClean.store.get('agents'), {});
    sClean.setParams({ status: 'idle' }, 'replace');
    assert.deepEqual(sClean.store.get('agents'), { status: 'idle' });
    sClean.state.local('persisted', wb.WORKBENCH_VIEW_FILTERS_KEY, null).value = null;
    assert.deepEqual(sClean.store.get('agents'), {});
    sClean.close();
  });

  it('renders plugin nav primary top-end and secondary bottom-end badges independently with preserveDom (task-215)', async () => {
    const { signal } = await import('@imp/core/reactive');
    type Listener = (ev: unknown) => void;
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      readonly dataset: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      children: FakeEl[] = [];
      parentNode: FakeEl | null = null;
      className = '';
      id = '';
      type = '';
      name = '';
      size = '';
      variant = '';
      tone = '';
      textContent = '';
      hidden = false;
      disabled = false;
      inert = false;
      tabIndex = 0;
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      append(...nodes: FakeEl[]): void {
        for (const n of nodes) {
          if (n.parentNode) n.remove();
          n.parentNode = this;
          this.children.push(n);
        }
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
      addEventListener(): void {}
    }
    class FakeDoc {
      readonly documentElement = { dir: 'ltr' };
      readonly defaultView = {
        innerWidth: 1440,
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

    const doc = new FakeDoc();
    const root = doc.createElement('div');
    const rail = doc.createElement('div');
    const indicator = signal<wb.ChromeIndicator | null>({
      tone: 'accent',
      count: 0,
      cap: 99,
      tooltip: 'Tasks',
      ariaLabel: 'Tasks',
    });
    const slots = signal<readonly wb.ChromeSlotContribution[]>([{
      id: 'tasks',
      plugin: 'tasks',
      region: 'bottom-nav',
      order: 30,
      icon: 'check-square',
      ariaLabel: 'Tasks',
      action: { kind: 'view', viewId: 'tasks' },
      indicator,
    }]);
    const ac = new AbortController();
    const mounted = wb.mountWorkbenchBottombar(root as unknown as HTMLElement, {
      view: signal('chat'),
      pages: signal([TEST_PAGES.byId.get('chat')!, wb.SETTINGS_PAGE_DESCRIPTOR]),
      pendingRestartCount: signal(0),
      keyboardOpen: signal(false),
      slots,
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as unknown as Parameters<typeof wb.mountWorkbenchBottombar>[1]['dispatcher'],
      signal: ac.signal,
      railRoot: rail as unknown as HTMLElement,
    });

    const nav = mounted.navElement as unknown as FakeEl;
    const tasksBtn = nav.children.find((c) => c.dataset['slotId'] === 'tasks')!;
    const tasksTip = nav.children.find((c) => c.tagName === 'IMP-TOOLTIP' && c.getAttribute('anchor') === tasksBtn.id)!;
    const wrap = tasksBtn.children[0]!;
    const primary = wrap.children[1]!;
    const secondary = wrap.children[2]!;
    assert.equal(primary.dataset['corner'], 'top-end');
    assert.equal(primary.dataset['part'], 'count');
    assert.equal(primary.variant, 'solid');
    assert.equal(primary.tone, 'accent');
    assert.equal(primary.hidden, true);
    assert.equal(secondary.dataset['corner'], 'bottom-end');
    assert.equal(secondary.dataset['part'], 'secondary-count');
    assert.equal(secondary.variant, 'solid');
    assert.equal(secondary.tone, 'danger');
    assert.equal(secondary.size, 'sm');
    assert.equal(secondary.getAttribute('aria-hidden'), 'true');
    assert.equal(secondary.hidden, true);
    assert.equal(wrap.dataset['dualBadge'], undefined);
    assert.equal(tasksBtn.getAttribute('aria-label'), 'Tasks');
    // Chat button keeps its secondary badge hidden when no secondary indicator is set.
    const chatWrap = nav.children.find((c) => c.dataset['slotId'] === 'chat')!.children[0]!;
    assert.equal(chatWrap.children[1]?.hidden, true);
    assert.equal(chatWrap.children[2]?.hidden, true);

    // Primary (in_progress) solo.
    indicator.value = { tone: 'accent', count: 4, cap: 99, tooltip: 'Tasks · 4 in progress', ariaLabel: 'Tasks · 4 in progress' };
    assert.equal(primary.hidden, false);
    assert.equal(primary.textContent, '4');
    assert.equal(primary.tone, 'accent');
    assert.equal(secondary.hidden, true);
    assert.equal(wrap.dataset['dualBadge'], undefined);
    assert.equal(tasksBtn.getAttribute('aria-label'), 'Tasks · 4 in progress');

    // Secondary (blocked) solo.
    indicator.value = {
      tone: 'accent',
      count: 0,
      cap: 99,
      secondary: { tone: 'danger', count: 2, cap: 99 },
      tooltip: 'Tasks · 2 blocked',
      ariaLabel: 'Tasks · 2 blocked',
    };
    assert.equal(primary.hidden, true);
    assert.equal(primary.textContent, '');
    assert.equal(secondary.hidden, false);
    assert.equal(secondary.textContent, '2');
    assert.equal(secondary.tone, 'danger');
    assert.equal(wrap.dataset['dualBadge'], undefined);
    assert.equal(tasksBtn.getAttribute('aria-label'), 'Tasks · 2 blocked');

    // Both simultaneously with 99+ cap, exact aria-label, and preserved DOM nodes across rail -> mobile resize.
    indicator.value = {
      tone: 'accent',
      count: 130,
      cap: 99,
      secondary: { tone: 'danger', count: 101 },
      tooltip: 'Tasks · 130 in progress, 101 blocked',
      ariaLabel: 'Tasks · 130 in progress, 101 blocked',
    };
    assert.equal(primary.hidden, false);
    assert.equal(primary.textContent, '99+');
    assert.equal(secondary.hidden, false);
    assert.equal(secondary.textContent, '99+');
    assert.equal(wrap.dataset['dualBadge'], 'true');
    assert.equal(tasksBtn.getAttribute('aria-label'), 'Tasks · 130 in progress, 101 blocked');
    assert.equal(tasksTip.getAttribute('text'), 'Tasks · 130 in progress, 101 blocked');
    assert.equal(nav.parentNode, rail);

    doc.defaultView.innerWidth = 375;
    for (const fn of doc.defaultView.listeners.get('resize') ?? []) fn({});
    assert.equal(nav.parentNode, mounted.element as unknown as FakeEl);
    assert.equal(wrap.children[1], primary, 'primary badge DOM node preserved');
    assert.equal(wrap.children[2], secondary, 'secondary badge DOM node preserved');

    // Secondary count=0 hides cleanly and clears data-dual-badge.
    indicator.value = {
      tone: 'accent',
      count: 1,
      cap: 99,
      secondary: { tone: 'danger', count: 0 },
      tooltip: 'Tasks · 1 in progress',
      ariaLabel: 'Tasks · 1 in progress',
    };
    assert.equal(secondary.hidden, true);
    assert.equal(secondary.textContent, '');
    assert.equal(wrap.dataset['dualBadge'], undefined);
    ac.abort();

    const badgeCss = readFileSync(resolve(REPO_ROOT, 'clients/web/components/badge.css'), 'utf8');
    const bottombarCss = readFileSync(resolve(WB_UI, 'bottombar.css'), 'utf8');
    assert.match(badgeCss, /:scope\[data-corner='bottom-end'\]\s*\{[\s\S]*?inset-block-end:\s*calc\(0px - var\(--imp-space-1\) - var\(--imp-space-0h\)\);/);
    assert.match(bottombarCss, /\.imp-wb-icon-wrap\[data-dual-badge='true'\]\s*>\s*\.imp-wb-nav-badge\[data-corner='top-end'\]/);
    assert.match(bottombarCss, /\.imp-wb-icon-wrap\[data-dual-badge='true'\]\s*>\s*\.imp-wb-nav-badge\[data-corner='bottom-end'\]/);
  });

  it('renders ChromeIndicator.gauge as a shared [data-imp-dial], suppresses count badges & More totals, and evicts stale L1 badges', async () => {
    const { signal } = await import('@imp/core/reactive');
    const shellMod = await import('../shell.ts');
    const fmt = (shellMod as unknown as {
      formatQuotaSummaryIndicator?: (q: unknown, title: string) => wb.ChromeIndicator;
    }).formatQuotaSummaryIndicator;
    assert.equal(typeof fmt, 'function', 'formatQuotaSummaryIndicator exported');

    const cases: Array<[unknown, Partial<wb.ChromeIndicator> & { gauge: number | null }]> = [
      [null, { tone: 'neutral', gauge: null, tooltip: 'Quota', ariaLabel: 'Quota' }],
      [{ health: 'unmetered', pct: null, window: '' }, { tone: 'neutral', gauge: null, ariaLabel: 'Quota — unmetered' }],
      [{ health: 'stale', pct: 82, window: '5m' }, { tone: 'neutral', gauge: null, glyph: 'ring', ariaLabel: 'Quota — stale (5m)' }],
      [{ health: 'warn', pct: null, window: '5m' }, { tone: 'warn', gauge: null, glyph: 'triangle', ariaLabel: 'Quota — warn (5m)' }],
      [{ health: 'ok', pct: 0, window: '5m' }, { tone: 'ok', gauge: 0, ariaLabel: 'Quota — 0% used (5m)' }],
      [{ health: 'ok', pct: 0.3, window: '5m' }, { tone: 'ok', gauge: 0.3, ariaLabel: 'Quota — <1% used (5m)' }],
      [{ health: 'ok', pct: 22, window: '20h' }, { tone: 'ok', gauge: 22, ariaLabel: 'Quota — 22% used (20h)' }],
      [{ health: 'warn', pct: 82, window: '5h' }, { tone: 'warn', gauge: 82, glyph: 'triangle', ariaLabel: 'Quota — 82% used (5h)' }],
      [{ health: 'danger', pct: 100, window: '5m' }, { tone: 'danger', gauge: 100, glyph: 'dot', ariaLabel: 'Quota — 100% used (5m)' }],
      [{ health: 'blocked', pct: 50, window: '5m' }, { tone: 'danger', gauge: 100, glyph: 'dot', ariaLabel: 'Quota — blocked (5m)' }],
      [{ health: 'exhausted', pct: null, window: '7d' }, { tone: 'danger', gauge: 100, glyph: 'dot', ariaLabel: 'Quota — exhausted (7d)' }],
      [{ health: 'ok', pct: Number.NaN, window: '5m' }, { tone: 'neutral', gauge: null }],
      [{ health: 'ok', pct: Number.POSITIVE_INFINITY, window: '5m' }, { tone: 'neutral', gauge: null }],
      [{ health: 'ok', pct: -5, window: '5m' }, { tone: 'ok', gauge: 0, ariaLabel: 'Quota — 0% used (5m)' }],
      [{ health: 'danger', pct: 125, window: '5m' }, { tone: 'danger', gauge: 100, glyph: 'dot', ariaLabel: 'Quota — 100% used (5m)' }],
    ];
    for (const [input, exp] of cases) {
      const got = fmt!(input, 'Quota') as wb.ChromeIndicator & { gauge?: number | null };
      assert.equal(got.count, undefined, `never sets count for ${JSON.stringify(input)}`);
      assert.equal(got.tone, exp.tone, `tone for ${JSON.stringify(input)}`);
      assert.equal(got.gauge, exp.gauge, `gauge for ${JSON.stringify(input)}`);
      assert.equal(got.glyph, exp.glyph, `glyph for ${JSON.stringify(input)}`);
      if (exp.ariaLabel) assert.equal(got.ariaLabel, exp.ariaLabel);
      if (exp.tooltip) assert.equal(got.tooltip, exp.tooltip);
    }

    type Listener = (ev: unknown) => void;
    class FakeEl {
      readonly tagName: string;
      readonly ownerDocument: FakeDoc;
      readonly dataset: Record<string, string> = {};
      readonly style: Record<string, string> = {};
      readonly attrs = new Map<string, string>();
      children: FakeEl[] = [];
      parentNode: FakeEl | null = null;
      className = '';
      id = '';
      type = '';
      name = '';
      size = '';
      variant = '';
      tone = '';
      textContent = '';
      hidden = false;
      disabled = false;
      inert = false;
      tabIndex = 0;
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      hasAttribute(k: string): boolean { return this.attrs.has(k); }
      toggleAttribute(k: string, force?: boolean): boolean {
        const on = force ?? !this.attrs.has(k);
        if (on) this.attrs.set(k, '');
        else this.attrs.delete(k);
        return on;
      }
      append(...nodes: FakeEl[]): void {
        for (const n of nodes) {
          if (n.parentNode) n.remove();
          n.parentNode = this;
          this.children.push(n);
        }
      }
      insertBefore(node: FakeEl, ref: FakeEl | null): FakeEl {
        if (node.parentNode) node.remove();
        node.parentNode = this;
        const idx = ref ? this.children.indexOf(ref) : -1;
        if (idx >= 0) this.children.splice(idx, 0, node);
        else this.children.push(node);
        return node;
      }
      replaceWith(next: FakeEl): void {
        if (!this.parentNode) return;
        this.parentNode.insertBefore(next, this);
        this.remove();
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
      addEventListener(): void {}
    }
    class FakeDoc {
      readonly documentElement = { dir: 'ltr' };
      readonly defaultView = {
        innerWidth: 443,
        listeners: new Map<string, Set<Listener>>(),
        addEventListener(type: string, fn: Listener): void {
          let set = this.listeners.get(type);
          if (!set) { set = new Set(); this.listeners.set(type, set); }
          set.add(fn);
        },
      };
      activeElement: FakeEl | null = null;
      createElement(tag: string): FakeEl { return new FakeEl(tag, this); }
      createElementNS(_ns: string, tag: string): FakeEl { return new FakeEl(tag, this); }
    }
    const findPart = (el: FakeEl, part: string): FakeEl | undefined => {
      if (el.getAttribute('data-part') === part || el.dataset['part'] === part) return el;
      for (const c of el.children) {
        const hit = findPart(c, part);
        if (hit) return hit;
      }
      return undefined;
    };

    const kv = new Map<string, string>();
    const cacheKey = 'imp-ui-v2:badges:inst:alice:default';
    kv.set(cacheKey, JSON.stringify({
      quota: { text: '22', tone: 'accent', variant: 'solid' },
      tasks: { text: '1', tone: 'accent', variant: 'solid' },
    }));
    const storage = {
      getItem: (k: string) => kv.get(k) ?? null,
      setItem: (k: string, v: string) => { kv.set(k, v); },
      removeItem: (k: string) => { kv.delete(k); },
    } as unknown as Storage;

    const doc = new FakeDoc();
    const settled = signal(false);
    const indicator = signal<wb.ChromeIndicator | null>(fmt!(null, 'Quota'));
    const mkPage = (id: string, order: number) => ({
      ...TEST_PAGES.byId.get('chat')!,
      id,
      title: id,
      ariaLabel: id,
      navOrder: order,
    });
    const pages = signal([
      mkPage('p1', 1), mkPage('p2', 2), mkPage('p3', 3),
      mkPage('p4', 4), mkPage('p5', 5),
      { ...TEST_PAGES.byId.get('quota')!, navOrder: 6 },
      wb.SETTINGS_PAGE_DESCRIPTOR,
    ]);
    const hooks = signal(new Map([['quota', { id: 'quota', indicator }]]));
    const ac = new AbortController();
    const mounted = wb.mountWorkbenchBottombar(doc.createElement('div') as unknown as HTMLElement, {
      view: signal('p1'),
      pages,
      pageHooks: hooks,
      pendingRestartCount: signal(0),
      keyboardOpen: signal(false),
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as never,
      signal: ac.signal,
      badgeCache: { storage, key: cacheKey, settled },
      navLayout: {
        layout: signal({ pinned: ['p1', 'p2', 'p3', 'p4', 'p5', 'quota'], unpinned: [] }),
        onSetPinned: () => {},
        onReset: () => {},
      } as never,
    });

    const nav = mounted.navElement as unknown as FakeEl;
    const btn = nav.children.find((c) => c.dataset['slotId'] === 'quota')!;
    const wrap = btn.children[0]!;
    const icon = wrap.children.find((c) => c.tagName === 'IMP-ICON')!;
    const badge = findPart(wrap, 'count')!;
    const pip = findPart(btn, 'indicator')!;
    const stage = findPart(wrap, 'dial-stage')!;
    assert.ok(stage && stage.hasAttribute('data-imp-dial'), 'mounts [data-imp-dial] stage');
    assert.equal(btn.dataset['gauge'], 'true');
    assert.equal(icon.hidden, true);
    assert.equal(badge.hidden, true, 'legacy cached 22 badge never flashes before settle');
    assert.equal(badge.textContent, '');
    assert.deepEqual(JSON.parse(kv.get(cacheKey)!), { tasks: { text: '1', tone: 'accent', variant: 'solid' } });
    assert.equal(findPart(stage, 'dial-pct-num')!.textContent, '\u2014');
    assert.equal(findPart(stage, 'dial-pct-sym')!.hidden, true);
    assert.equal(findPart(stage, 'dial-arc')!.hasAttribute('hidden'), true);
    assert.equal(pip.hidden, true);

    // 0% -> <1% -> 22% (even with stray count: 22) -> 82% warn -> 100% blocked -> stale preserves DOM.
    indicator.value = fmt!({ health: 'ok', pct: 0, window: '5m' }, 'Quota');
    assert.equal(findPart(wrap, 'dial-stage'), stage, 'preserveDom across updates');
    assert.equal(findPart(stage, 'dial-pct-num')!.textContent, '0');
    assert.equal(findPart(stage, 'dial-pct-sym')!.textContent, '%');
    assert.equal(findPart(stage, 'dial-arc')!.hasAttribute('hidden'), true);
    assert.equal(stage.getAttribute('data-tone'), 'ok');

    indicator.value = fmt!({ health: 'ok', pct: 0.3, window: '5m' }, 'Quota');
    assert.equal(findPart(stage, 'dial-pct-num')!.textContent, '<1');
    assert.equal(findPart(stage, 'dial-arc')!.hasAttribute('hidden'), false);
    assert.equal(findPart(stage, 'dial-arc')!.getAttribute('stroke-dasharray'), '0.3 100');

    indicator.value = { ...fmt!({ health: 'ok', pct: 22, window: '20h' }, 'Quota'), count: 22 };
    assert.equal(badge.hidden, true, 'gauge structurally suppresses primary count badge');
    assert.equal(findPart(stage, 'dial-pct-num')!.textContent, '22');
    assert.equal(findPart(stage, 'dial-arc')!.getAttribute('stroke-dasharray'), '22 100');
    assert.equal(pip.hidden, true);
    assert.equal(JSON.parse(kv.get(cacheKey)!)['quota'], undefined);

    indicator.value = fmt!({ health: 'warn', pct: 82, window: '5h' }, 'Quota');
    assert.equal(stage.getAttribute('data-tone'), 'warn');
    assert.equal(pip.hidden, false);
    assert.equal(pip.dataset['glyph'], 'triangle');
    assert.equal(pip.dataset['tone'], 'warn');

    indicator.value = fmt!({ health: 'blocked', pct: 100, window: '5m' }, 'Quota');
    assert.equal(findPart(stage, 'dial-pct-num')!.textContent, '100');
    assert.equal(findPart(stage, 'dial-pct')!.hasAttribute('data-wide'), true);
    assert.equal(stage.getAttribute('data-tone'), 'danger');
    assert.equal(pip.dataset['glyph'], 'dot');

    indicator.value = fmt!({ health: 'stale', pct: 82, window: '5m' }, 'Quota');
    assert.equal(findPart(stage, 'dial-pct-num')!.textContent, '\u2014');
    assert.equal(stage.getAttribute('data-tone'), 'neutral');
    assert.equal(pip.dataset['glyph'], 'ring');

    // Switching back to null restores static icon and clears data-gauge.
    indicator.value = null;
    assert.equal(stage.hidden, true);
    assert.equal(icon.hidden, false);
    assert.equal(btn.dataset['gauge'], undefined);

    // Overflow into More at 320px: gauge (even with stray count: 22) adds 0 to More count; warn shows pip only.
    indicator.value = { ...fmt!({ health: 'ok', pct: 22, window: '5m' }, 'Quota'), count: 22 };
    doc.defaultView.innerWidth = 320;
    for (const fn of doc.defaultView.listeners.get('resize') ?? []) fn({});
    const more = nav.children.find((c) => c.dataset['part'] === 'nav-customize')!;
    assert.equal(more.dataset['overflow'], 'true');
    assert.equal(findPart(more, 'count')!.hidden, true, 'quota gauge adds 0 to More count');
    assert.equal(findPart(more, 'indicator')!.hidden, true, 'ok gauge adds no More pip');
    indicator.value = fmt!({ health: 'warn', pct: 82, window: '5m' }, 'Quota');
    assert.equal(findPart(more, 'count')!.hidden, true);
    assert.equal(findPart(more, 'indicator')!.hidden, false);
    assert.equal(findPart(more, 'indicator')!.dataset['glyph'], 'triangle');
    ac.abort();
  });

  it('builds workbench.omnibox.go (>) targets with active-view priority, disabled-plugin omission, and leading-> channel normalization (task-311)', async () => {
    const shellMod = await import('../shell.ts');
    const layouts = [
      { id: 'layout:workbench:default', label: 'Default layout', description: 'Reset layout', category: 'Layouts', icon: 'eye', badge: 'Layout', commandId: 'workbench.layout.reset', scoreBoost: 95 },
      { id: 'layout:swarm:chat', label: 'Chat', description: 'Open Chat', category: 'Layouts', icon: 'message-circle', badge: 'Layout', commandId: 'workbench.view.chat', scoreBoost: 95 },
      { id: 'layout:tasks:tasks', label: 'Tasks', description: 'Open Tasks', category: 'Layouts', icon: 'check-square', badge: 'Layout', commandId: 'workbench.view.tasks', scoreBoost: 95 },
      { id: 'layout:models:quota', label: 'Quota', description: 'Open Quota', category: 'Layouts', icon: 'gauge', badge: 'Layout', commandId: 'workbench.view.quota', scoreBoost: 95 },
      { id: 'layout:models:slots', label: 'Quota: Slots', description: 'Shared slots', category: 'Layouts', icon: 'gauge', badge: 'Layout', commandId: 'workbench.view.quota', args: { tab: 'slots' }, scoreBoost: 95 },
      { id: 'layout:workbench:settings', label: 'Settings', description: 'Open Settings', category: 'Layouts', icon: 'settings', badge: 'Layout', commandId: 'workbench.view.settings', scoreBoost: 95 },
    ];
    const sections = [
      { id: 'ui.shortcuts', category: 'ui', title: 'Shortcuts', description: 'Keyboard bindings', order: 20, fields: [] },
      { id: 'ui.appearance', category: 'ui', title: 'Appearance', description: 'Theme & density', order: 10, fields: [] },
    ];

    // On Chat with empty query: Views + Layouts shown, Settings sections hidden to avoid clutter.
    const onChat = shellMod.buildWorkbenchGoItems({
      activeView: 'chat',
      query: '',
      layouts,
      disabledPlugins: [],
      sections: sections as never,
    });
    assert.ok(onChat.some((i) => i.id === 'go:view:chat' && i.category === 'Views' && i.badge === 'Current'));
    assert.ok(onChat.some((i) => i.id === 'go:view:tasks' && i.category === 'Views'));
    assert.ok(onChat.some((i) => i.id === 'go:layout:workbench:default' && i.category === 'Layouts'));
    assert.ok(onChat.some((i) => i.id === 'go:layout:models:slots' && i.category === 'Layouts'));
    assert.equal(onChat.some((i) => i.id.startsWith('go:settings:')), false);
    assert.equal(onChat.some((i) => i.label.startsWith('#')), false);

    // On Settings with empty query: Settings sections appear and outrank global Views.
    const onSettings = shellMod.buildWorkbenchGoItems({
      activeView: 'settings',
      query: '',
      layouts,
      disabledPlugins: [],
      sections: sections as never,
    });
    const appSec = onSettings.find((i) => i.id === 'go:settings:ui.appearance');
    const shortSec = onSettings.find((i) => i.id === 'go:settings:ui.shortcuts');
    const chatView = onSettings.find((i) => i.id === 'go:view:chat');
    assert.ok(appSec && shortSec && chatView);
    assert.ok((appSec.scoreBoost ?? 0) > (shortSec.scoreBoost ?? 0));
    assert.ok((shortSec.scoreBoost ?? 0) > (chatView.scoreBoost ?? 0));
    assert.equal(appSec.commandId, 'workbench.view.settings');
    assert.deepEqual(appSec.args, { section: 'ui.appearance', q: '' });

    // Typed query from Chat exposes Settings sections at lower boost; active Quota boosts its sub-layouts.
    const searched = shellMod.buildWorkbenchGoItems({ activeView: 'chat', query: 'short', layouts, disabledPlugins: [], sections: sections as never });
    assert.ok(searched.some((i) => i.id === 'go:settings:ui.shortcuts' && (i.scoreBoost ?? 999) < 200));
    const onQuota = shellMod.buildWorkbenchGoItems({ activeView: 'quota', query: '', layouts, disabledPlugins: [], sections: sections as never });
    const slots = onQuota.find((i) => i.id === 'go:layout:models:slots');
    assert.ok(slots && (slots.scoreBoost ?? 0) >= 500);

    // Disabling swarm and tasks omits their views/layouts cleanly (even if still present in layouts array).
    const disabled = shellMod.buildWorkbenchGoItems({ activeView: 'settings', query: '', layouts, disabledPlugins: ['swarm', 'tasks'], sections: [] });
    assert.equal(disabled.some((i) => i.id === 'go:view:chat' || i.id === 'go:view:tasks' || i.id === 'go:view:agents'), false);
    assert.ok(disabled.some((i) => i.id === 'go:view:settings'));

    // enqueueReplySend strips accidental leading '>' and keeps canonical bare channel ID.
    const { signal } = await import('@imp/core/reactive');
    const enqueued: Array<Record<string, unknown>> = [];
    const fakeState = {
      outbox: signal([{ clientOpId: 'op-ch', status: 'queued', ops: [], action: { kind: 'channel.create', payload: { name: 'ops' } } }]),
      enqueue: async (tx: Record<string, unknown>) => { enqueued.push(tx); return tx; },
    };
    const omniMod = await import('../omnibox.ts');
    await omniMod.enqueueReplySend(fakeState as never, {
      target: { kind: 'omni' },
      body: 'hi',
      mentions: [],
      attachments: [],
      channel: ' >Ops ',
    });
    assert.deepEqual(enqueued[0]?.['dependsOn'], ['op-ch']);
    assert.equal(((enqueued[0]?.['action'] as Record<string, unknown>)?.['payload'] as Record<string, unknown>)?.['channel'], 'ops');
  });

  it('expands desktop nav rail by default, suppresses duplicate tooltips, preserves focus & persists collapse state (task-335)', async () => {
    const { signal } = await import('@imp/core/reactive');
    const { createState } = await import('../../../../clients/web/core/state.ts');
    const { createMemoryTransport } = await import('../../../../clients/web/core/transports/memory.ts');
    const { purgeInstance } = await import('../../../../clients/web/core/idb.ts');

    assert.equal(wb.RAIL_BREAKPOINT_PX, 600);
    assert.equal(wb.RAIL_EXPAND_BREAKPOINT_PX, 1024);
    assert.equal(wb.RAIL_TOGGLE_BUTTON_ID, 'imp-wb-rail-toggle');
    assert.equal(wb.WORKBENCH_RAIL_COLLAPSED_KEY, 'workbench.nav.rail_collapsed.v1');

    // Pure breakpoint resolution: <600 phone bottom (false), 600..1023 compact default, >=1024 expanded default.
    assert.equal(wb.resolveRailExpanded(375, false, true), false);
    assert.equal(wb.resolveRailExpanded(599, false, false), false);
    assert.equal(wb.resolveRailExpanded(600, false, false), false);
    assert.equal(wb.resolveRailExpanded(768, false, true), true);
    assert.equal(wb.resolveRailExpanded(1023, false, false), false);
    assert.equal(wb.resolveRailExpanded(1024, false, false), true);
    assert.equal(wb.resolveRailExpanded(1024, true, true), false);
    assert.equal(wb.resolveRailExpanded(1440, false, false), true);
    assert.equal(wb.resolveRailExpanded(1440, true, false), false);
    assert.equal(wb.resolveRailExpanded(Number.NaN, false, false), false);

    // Persistence store: state.local('persisted') + instance-scoped wbStorageKey boot hint (zero boot flash).
    const makeMemStorage = () => {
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
    };
    const idbBacking = makeMemStorage();
    const bootBacking = makeMemStorage();
    const transport = createMemoryTransport({ storeId: 'default', storeUid: 'uid-rail-1' });
    const makeState = () => createState({
      storeId: 'default',
      transport,
      storage: wb.createWorkbenchLocalStateStorage(idbBacking),
      channelFactory: null,
      url: null,
    });

    const s1 = makeState();
    const p1 = wb.createWorkbenchRailPrefStore({ state: s1, instanceId: 'inst_rail', bootStorage: bootBacking });
    assert.equal(p1.desktopCollapsed.peek(), false, 'fresh desktop session starts expanded');
    await s1.ready;
    p1.hydrate();
    assert.equal(p1.desktopCollapsed.peek(), false);
    // Phone toggle is a no-op; tablet toggle is session-local and never clobbers desktop preference.
    assert.equal(p1.toggle(375), false);
    assert.equal(p1.desktopCollapsed.peek(), false);
    assert.equal(p1.toggle(768), true);
    assert.equal(p1.compactExpanded.peek(), true);
    assert.equal(p1.desktopCollapsed.peek(), false);
    assert.equal(bootBacking.getItem(wb.wbStorageKey('inst_rail', 'rail')), null);
    // Desktop collapse persists to both state.local('persisted') and boot hint.
    assert.equal(p1.toggle(1440), false);
    assert.equal(p1.desktopCollapsed.peek(), true);
    assert.equal(bootBacking.getItem(wb.wbStorageKey('inst_rail', 'rail')), '1');
    // Toggling on tablet while desktop is collapsed leaves desktopCollapsed=true.
    assert.equal(p1.toggle(768), false);
    assert.equal(p1.toggle(768), true);
    assert.equal(p1.desktopCollapsed.peek(), true);
    await Promise.resolve();
    p1.dispose();
    s1.dispose();

    // Reload: synchronous boot hint yields collapsed BEFORE state.ready resolves (0-CLS).
    const s2 = makeState();
    const p2 = wb.createWorkbenchRailPrefStore({ state: s2, instanceId: 'inst_rail', bootStorage: bootBacking });
    assert.equal(p2.desktopCollapsed.peek(), true, 'collapsed on frame 0 before async hydrate');
    assert.equal(p2.compactExpanded.peek(), false, 'tablet defaults back to compact on reload');
    await s2.ready;
    p2.hydrate();
    assert.equal(p2.desktopCollapsed.peek(), true);
    p2.dispose();
    s2.dispose();

    // Authoritative state.local('persisted') restores even when boot hint is absent, and overrides stale hint.
    bootBacking.removeItem(wb.wbStorageKey('inst_rail', 'rail'));
    const s3 = makeState();
    const p3 = wb.createWorkbenchRailPrefStore({ state: s3, instanceId: 'inst_rail', bootStorage: bootBacking });
    assert.equal(p3.desktopCollapsed.peek(), false);
    await s3.ready;
    p3.hydrate();
    assert.equal(p3.desktopCollapsed.peek(), true, 'IDB persisted state restores collapsed');
    assert.equal(bootBacking.getItem(wb.wbStorageKey('inst_rail', 'rail')), '1');
    assert.equal(p3.toggle(1440, true), true, 'explicit expand restores expanded');
    assert.equal(p3.desktopCollapsed.peek(), false);
    assert.equal(bootBacking.getItem(wb.wbStorageKey('inst_rail', 'rail')), null);
    await Promise.resolve();
    p3.dispose();
    s3.dispose();

    // Stale boot hint '1' is corrected when persisted state explicitly stores false.
    bootBacking.setItem(wb.wbStorageKey('inst_rail', 'rail'), '1');
    const s4 = makeState();
    const p4 = wb.createWorkbenchRailPrefStore({ state: s4, instanceId: 'inst_rail', bootStorage: bootBacking });
    await s4.ready;
    p4.hydrate();
    assert.equal(p4.desktopCollapsed.peek(), false);
    assert.equal(bootBacking.getItem(wb.wbStorageKey('inst_rail', 'rail')), null);
    // Pre-hydrate user toggle wins over stored value; purgeInstance wipes the scoped boot key only.
    p4.toggle(1440, false);
    bootBacking.setItem(wb.wbStorageKey('inst_other', 'rail'), '1');
    await purgeInstance('inst_rail', { indexedDB: null, localStorage: bootBacking, sessionStorage: null });
    assert.equal(bootBacking.getItem(wb.wbStorageKey('inst_rail', 'rail')), null);
    assert.equal(bootBacking.getItem(wb.wbStorageKey('inst_other', 'rail')), '1');
    p4.clear({ persist: true });
    assert.equal(p4.desktopCollapsed.peek(), false);
    p4.dispose();
    s4.dispose();

    // mountWorkbenchBottombar: labels, toggle button, tooltip suppression, dynamic slots & focus preservation.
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
      isConnected = true;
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
      constructor(tag: string, doc: FakeDoc) { this.tagName = tag.toUpperCase(); this.ownerDocument = doc; }
      get firstChild(): FakeEl | null { return this.children[0] ?? null; }
      get nextSibling(): FakeEl | null {
        if (!this.parentNode) return null;
        const i = this.parentNode.children.indexOf(this);
        return i >= 0 ? (this.parentNode.children[i + 1] ?? null) : null;
      }
      setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
      getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
      removeAttribute(k: string): void { this.attrs.delete(k); }
      contains(other: unknown): boolean {
        if (other === this) return true;
        return this.children.some((c) => c.contains(other));
      }
      closest(sel: string): FakeEl | null {
        const want = sel.toUpperCase();
        for (let cur: FakeEl | null = this; cur; cur = cur.parentNode) {
          if (cur.tagName === want) return cur;
        }
        return null;
      }
      focus(): void { this.ownerDocument.activeElement = this; }
      append(...nodes: FakeEl[]): void {
        for (const n of nodes) {
          if (n.parentNode) n.remove();
          n.parentNode = this;
          this.children.push(n);
        }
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
      querySelectorAll(sel: string): FakeEl[] {
        const out: FakeEl[] = [];
        const walk = (n: FakeEl): void => {
          for (const c of n.children) {
            if (sel === 'imp-popover[open]') {
              if (c.tagName === 'IMP-POPOVER' && c.getAttribute('open') !== null) out.push(c);
            } else if (c.tagName === sel.toUpperCase()) {
              out.push(c);
            }
            walk(c);
          }
        };
        walk(this);
        return out;
      }
      querySelector(sel: string): FakeEl | null { return this.querySelectorAll(sel)[0] ?? null; }
      addEventListener(type: string, fn: Listener, opts?: { signal?: AbortSignal }): void {
        if (opts?.signal?.aborted) return;
        let set = this.listeners.get(type);
        if (!set) { set = new Set(); this.listeners.set(type, set); }
        set.add(fn);
        opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
      }
      emit(type: string, ev: Record<string, unknown> = {}): void {
        for (const fn of this.listeners.get(type) ?? []) fn({ preventDefault() {}, ...ev });
      }
    }
    class FakeBtn extends FakeEl {}
    class FakeDoc {
      readonly documentElement = { dir: 'ltr' };
      readonly defaultView = {
        innerWidth: 1440,
        listeners: new Map<string, Set<Listener>>(),
        addEventListener(type: string, fn: Listener): void {
          let set = this.listeners.get(type);
          if (!set) { set = new Set(); this.listeners.set(type, set); }
          set.add(fn);
        },
      };
      activeElement: FakeEl | null = null;
      createElement(tag: string): FakeEl {
        return tag.toLowerCase() === 'button' ? new FakeBtn(tag, this) : new FakeEl(tag, this);
      }
    }

    g['HTMLElement'] = FakeEl;
    g['HTMLButtonElement'] = FakeBtn;
    try {
      const doc = new FakeDoc();
      const root = doc.createElement('div');
      const rail = doc.createElement('div');
      const railCollapsed = signal(false);
      const compactRailExpanded = signal(false);
      const indicator = signal<wb.ChromeIndicator | null>({
        tone: 'accent',
        count: 7,
        tooltip: 'Tasks · 7 in progress',
        ariaLabel: 'Tasks · 7 in progress',
      });
      const slots = signal<readonly wb.ChromeSlotContribution[]>([
        {
          id: 'tasks',
          plugin: 'tasks',
          region: 'bottom-nav',
          order: 30,
          icon: 'check-square',
          label: 'Tasks',
          ariaLabel: 'Tasks board',
          action: { kind: 'view', viewId: 'tasks' },
          indicator,
        },
        {
          id: 'demo.widget',
          plugin: 'demo',
          region: 'bottom-nav',
          order: 40,
          icon: 'bot',
          ariaLabel: 'Agents',
          action: { kind: 'view', viewId: 'agents' },
          mountWidget(host) {
            const h = host as unknown as FakeEl;
            const btn = doc.createElement('button');
            const tip = doc.createElement('imp-tooltip');
            tip.setAttribute('text', 'Agents: 2 working');
            const pop = doc.createElement('imp-popover');
            const innerTip = doc.createElement('imp-tooltip');
            innerTip.setAttribute('text', 'Quiet motion');
            pop.append(innerTip);
            h.append(btn, tip, pop);
          },
        },
      ]);
      const dispatched: Array<{ id: string; source?: string }> = [];
      const expandedEvents: boolean[] = [];
      const ac = new AbortController();
      const mounted = wb.mountWorkbenchBottombar(root as unknown as HTMLElement, {
        view: signal('chat'),
        pages: signal<readonly wb.WorkbenchPageDescriptor[]>([
          TEST_PAGES.byId.get('chat')!,
          wb.SETTINGS_PAGE_DESCRIPTOR,
        ]),
        pageUnread: signal<ReadonlyMap<string, wb.WorkbenchPageUnreadState>>(
          new Map([['chat', { count: 3, mentionPip: false }]]),
        ),
        pendingRestartCount: signal(1),
        keyboardOpen: signal(false),
        slots,
        railCollapsed,
        compactRailExpanded,
        navigateView: () => {},
        dispatcher: {
          dispatch: async (id: string, _args?: unknown, ctx?: { source?: string }) => {
            dispatched.push({ id, source: ctx?.source });
            return { ok: true, value: undefined };
          },
        } as unknown as Parameters<typeof wb.mountWorkbenchBottombar>[1]['dispatcher'],
        signal: ac.signal,
        railRoot: rail as unknown as HTMLElement,
        onExpandedChange: (exp) => expandedEvents.push(exp),
      });

      const { hasIcon, RTL_FLIP_ICONS } = await import('@imp/components/icon');
      assert.equal(hasIcon('menu'), true, 'menu hamburger glyph must be registered');
      assert.equal(RTL_FLIP_ICONS.has('menu'), false, 'menu hamburger glyph must not flip in RTL');

      const nav = mounted.navElement as unknown as FakeEl;
      const toggle = mounted.railToggle as unknown as FakeEl;
      assert.ok(toggle, 'railToggle mounted when railRoot is provided');
      assert.equal(toggle.id, 'imp-wb-rail-toggle');
      assert.equal(toggle.dataset['slotId'], undefined, 'toggle must not carry data-slot-id');
      assert.equal(toggle.dataset['part'], 'rail-toggle');
      assert.equal(toggle.getAttribute('aria-controls'), nav.id);
      assert.equal(toggle.getAttribute('aria-expanded'), 'true');
      assert.equal(toggle.getAttribute('aria-label'), 'Collapse navigation');
      assert.equal(nav.dataset['expanded'], 'true');
      assert.equal(rail.dataset['expanded'], 'true');
      const railHeader = rail.children[0]!;
      assert.equal(railHeader.className, 'imp-wb-rail-header');
      assert.equal(railHeader.dataset['part'], 'rail-header');
      assert.equal(railHeader.getAttribute('data-safe-work-rect'), '', 'rail header scopes toggle tooltip safeWorkRect');
      assert.equal(toggle.parentNode, railHeader, 'toggle lives in top rail header');
      assert.equal(rail.children[1], nav, 'rail header precedes nav in DOM/Tab order');
      const labelOf = (btn: FakeEl) => btn.children.find((c) => c.dataset['part'] === 'nav-label');
      const chatBtn = nav.children.find((c) => c.dataset['slotId'] === 'chat')!;
      assert.equal(nav.children[0], chatBtn, 'first view slot (Chat) is first item inside nav below header');
      assert.equal(nav.children.some((c) => c.dataset['slotId'] === 'back' || c.id === 'imp-wb-btn-back'), false, 'Back must not mount in unified nav');
      assert.equal(chatBtn.tabIndex, 0, 'roving tabindex starts at the first view slot');
      assert.equal((mounted.buttons.settings as unknown as FakeEl).tabIndex, -1, 'settings must not capture initial roving tabindex');
      assert.equal(toggle.children.length, 1, 'hamburger toggle is icon-only');
      assert.equal(toggle.children[0]!.name, 'menu');

      assert.equal(labelOf(toggle), undefined, 'hamburger toggle carries no inline nav-label');
      assert.equal(labelOf(chatBtn)?.textContent, 'Chat');
      assert.equal(labelOf(mounted.buttons.settings as unknown as FakeEl)?.textContent, 'Settings');
      const tasksBtn = nav.children.find((c) => c.dataset['slotId'] === 'tasks')!;
      assert.equal(labelOf(tasksBtn)?.textContent, 'Tasks', 'visible label uses concise slot label, not indicator ariaLabel');
      assert.equal(tasksBtn.getAttribute('aria-label'), 'Tasks · 7 in progress');
      const widgetHost = nav.children.find((c) => c.dataset['slotHost'] === 'demo.widget')!;
      const widgetBtn = widgetHost.querySelector('button')!;
      assert.equal(labelOf(widgetBtn)?.textContent, 'Agents', 'mountWidget slot receives aligned nav label');

      // Duplicate tooltips suppressed on labeled nav items while expanded; icon-only toggle & popover-internal tooltip stay enabled.
      const chatTip = nav.children.find((c) => c.tagName === 'IMP-TOOLTIP' && c.getAttribute('anchor') === chatBtn.id)!;
      const tasksTip = nav.children.find((c) => c.tagName === 'IMP-TOOLTIP' && c.getAttribute('anchor') === tasksBtn.id)!;
      const widgetTip = widgetHost.children[1]!;
      const innerPopTip = widgetHost.children[2]!.children[0]!;
      const toggleTip = railHeader.children.find((c) => c.tagName === 'IMP-TOOLTIP')!;
      for (const t of [chatTip, tasksTip, widgetTip]) {
        assert.equal(t.getAttribute('placement'), 'end');
        assert.notEqual(t.getAttribute('disabled'), null, 'expanded rail suppresses duplicate tooltips');
      }
      assert.equal(toggleTip.getAttribute('placement'), 'end');
      assert.equal(toggleTip.getAttribute('disabled'), null, 'icon-only toggle tooltip stays enabled while expanded');
      assert.equal(toggleTip.getAttribute('text'), 'Collapse navigation');
      assert.equal(innerPopTip.getAttribute('disabled'), null, 'tooltip inside popover stays enabled');

      // Click & keyboard activation immediately dismiss any open toggle tooltip and dispatch workbench.nav.toggle_rail.
      let popOpen = true;
      let hideCalls = 0;
      const tipPop = toggleTip as unknown as FakeEl & { matches: (s: string) => boolean; hidePopover: () => void };
      tipPop.matches = (s) => s === ':popover-open' && popOpen;
      tipPop.hidePopover = () => { popOpen = false; hideCalls++; };
      toggleTip.setAttribute('open', '');
      toggle.emit('click', { detail: 1 });
      assert.equal(toggleTip.getAttribute('open'), null);
      assert.equal(hideCalls, 1, 'activating toggle hides open tooltip popover immediately');
      toggle.emit('click', { detail: 0 });
      assert.deepEqual(dispatched, [
        { id: 'workbench.nav.toggle_rail', source: 'pointer' },
        { id: 'workbench.nav.toggle_rail', source: 'keyboard' },
      ]);

      // Collapse re-enables end-placed nav tooltips, updates aria-expanded/label, keeps menu icon & dismisses open toggle tooltip.
      popOpen = true;
      toggleTip.setAttribute('open', '');
      railCollapsed.value = true;
      assert.equal(nav.dataset['expanded'], 'false');
      assert.equal(rail.dataset['expanded'], 'false');
      assert.equal(toggle.getAttribute('aria-expanded'), 'false');
      assert.equal(toggle.getAttribute('aria-label'), 'Expand navigation');
      assert.equal(toggle.children[0]!.name, 'menu');
      assert.equal(toggleTip.getAttribute('open'), null);
      assert.equal(hideCalls, 2, 'state change dismisses open toggle tooltip popover immediately');
      for (const t of [chatTip, tasksTip, widgetTip, toggleTip]) {
        assert.equal(t.getAttribute('disabled'), null, 'collapsed rail re-enables end tooltips');
        assert.equal(t.getAttribute('placement'), 'end');
      }
      assert.equal(toggleTip.getAttribute('text'), 'Expand navigation');

      // Resize across tablet (768) -> phone (375, focus on toggle moves to active nav btn) -> desktop (1440).
      const resizeTo = (w: number) => {
        doc.defaultView.innerWidth = w;
        for (const fn of doc.defaultView.listeners.get('resize') ?? []) fn({});
      };
      resizeTo(768);
      assert.equal(nav.dataset['expanded'], 'false');
      compactRailExpanded.value = true;
      assert.equal(nav.dataset['expanded'], 'true');
      toggle.focus();
      resizeTo(375);
      assert.equal(nav.parentNode, mounted.element as unknown as FakeEl);
      assert.equal(nav.dataset['expanded'], 'false');
      assert.equal(rail.hidden, true);
      assert.equal(railHeader.hidden, true);
      assert.equal(toggle.hidden, true);
      assert.equal(toggle.inert, true);
      assert.notEqual(toggleTip.getAttribute('disabled'), null, 'mobile suppresses hidden toggle tooltip');
      assert.equal(chatTip.getAttribute('placement'), 'top');
      assert.equal(chatTip.getAttribute('disabled'), null);
      assert.equal(doc.activeElement, chatBtn, 'focus on hidden toggle transfers to active nav button');

      resizeTo(1440);
      assert.equal(rail.children[0], railHeader, 'rail header remains above nav after returning from mobile');
      assert.equal(rail.children[1], nav, 'nav returns directly below rail header');
      assert.equal(nav.dataset['expanded'], 'false', 'desktop collapsed preference preserved after tablet+phone');
      assert.equal(railHeader.hidden, false);
      assert.equal(toggle.hidden, false);
      assert.equal(toggle.inert, false);
      assert.equal(toggleTip.getAttribute('disabled'), null);
      assert.equal(toggleTip.getAttribute('text'), 'Expand navigation');
      assert.equal(doc.activeElement, chatBtn, 'nav button focus preserved');
      assert.deepEqual(expandedEvents, [true, false, true, false]);

      // Dynamic slot removal keeps settings last and cleans up header on abort; reserved 'back' slot is rejected.
      slots.value = [{
        id: 'back',
        plugin: 'rogue',
        region: 'bottom-nav',
        order: 1,
        icon: 'arrow-left',
        ariaLabel: 'Back',
        action: { kind: 'command', commandId: 'workbench.nav.back' },
      }];
      assert.equal(nav.children.filter((c) => c.dataset['slotId']).map((c) => c.dataset['slotId']).join(','), 'chat,settings');
      slots.value = [];
      assert.equal(nav.children.filter((c) => c.dataset['slotId']).map((c) => c.dataset['slotId']).join(','), 'chat,settings');
      ac.abort();
      assert.equal(toggle.parentNode?.parentNode, null, 'rail header detached on abort');

      // Async page hydration ([settings] -> [chat, settings]) moves initial roving tabindex to first view before user focus.
      const latePages = signal<readonly wb.WorkbenchPageDescriptor[]>([wb.SETTINGS_PAGE_DESCRIPTOR]);
      const lateAc = new AbortController();
      const lateRoot = doc.createElement('div');
      const lateMounted = wb.mountWorkbenchBottombar(lateRoot as unknown as HTMLElement, {
        view: signal('settings'),
        pages: latePages,
        pendingRestartCount: signal(0),
        keyboardOpen: signal(false),
        navigateView: () => {},
        dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as unknown as Parameters<typeof wb.mountWorkbenchBottombar>[1]['dispatcher'],
        signal: lateAc.signal,
      });
      const lateSettings = lateMounted.buttons.settings as unknown as FakeEl;
      assert.equal(lateSettings.tabIndex, 0);
      latePages.value = [TEST_PAGES.byId.get('chat')!, wb.SETTINGS_PAGE_DESCRIPTOR];
      const lateNav = lateMounted.navElement as unknown as FakeEl;
      const lateChat = lateNav.children.find((c) => c.dataset['slotId'] === 'chat')!;
      assert.equal(lateChat.tabIndex, 0, 'late-hydrated first view becomes initial roving tab stop');
      assert.equal(lateSettings.tabIndex, -1);
      lateAc.abort();
    } finally {
      if (prevHtmlEl === undefined) delete g['HTMLElement']; else g['HTMLElement'] = prevHtmlEl;
      if (prevHtmlBtn === undefined) delete g['HTMLButtonElement']; else g['HTMLButtonElement'] = prevHtmlBtn;
    }

    // Hygiene: bottombar.ts never touches raw browser storage; bottombar.css stays compositor-only, logical & footer-free.
    const bottombarSrc = readFileSync(resolve(WB_UI, 'bottombar.ts'), 'utf8');
    const bottombarCss = readFileSync(resolve(WB_UI, 'bottombar.css'), 'utf8');
    assert.equal(/\b(?:localStorage|sessionStorage|indexedDB)\b/.test(bottombarSrc), false, 'bottombar.ts must not touch browser storage');
    assert.doesNotMatch(bottombarSrc, /rail-footer|railFooter/);
    assert.doesNotMatch(bottombarCss, /rail-footer/);
    assert.match(
      bottombarCss,
      /\[data-plugins-pending='true'\]:not\(\[data-active-plugin-ready='true'\]\)\s*\.imp-wb-rail-header\s*\{\s*visibility:\s*hidden;\s*\}/,
    );
    assert.doesNotMatch(bottombarCss, /transition(?:-property)?\s*:[^;]*(?:inline-size|width|grid)/);
    assert.doesNotMatch(bottombarCss, /\b(?:margin|padding|border|inset)-(?:left|right)\b/);
  });

  it('supports omnibox task target, /tasks & /task slash routing, ? dedup, and Tasks Back unwinding (M2.3)', async () => {
    // Task target overrides a retained Chat thread param, keeps draft key stable across lazy 0:1
    // threadId null -> msg-1, and yields to chip dismissal or closing the task drawer.
    const lazyTask = wb.resolveOmniboxTarget('msg-42', false, 'task-185', null);
    assert.deepEqual(lazyTask, { kind: 'task', taskId: 'task-185', threadId: null, shortId: 'task-185' });
    const boundTask = wb.resolveOmniboxTarget('msg-42', false, 'task-185', 'msg-900');
    assert.deepEqual(boundTask, { kind: 'task', taskId: 'task-185', threadId: 'msg-900', shortId: 'task-185' });
    assert.equal(wb.targetKey(lazyTask), 'task:task-185');
    assert.equal(wb.targetKey(boundTask), 'task:task-185');
    assert.deepEqual(wb.resolveOmniboxTarget('msg-42', true, 'task-185', 'msg-900'), { kind: 'omni' });
    assert.deepEqual(wb.resolveOmniboxTarget('msg-42', false, '', null), { kind: 'thread', threadId: 'msg-42', shortId: '42' });

    let savedDrafts: Record<string, import('../index.ts').OmniboxDraft> = {};
    const drafts = wb.createDraftStore({
      loadSync: () => ({ ...savedDrafts }),
      save: (entries) => { savedDrafts = { ...entries }; },
    });
    drafts.set(wb.targetKey(lazyTask), { text: 'pending task note', attachments: [], updatedMs: 10 });
    drafts.set('thread:msg-42', { text: 'chat note', attachments: [], updatedMs: 20 });
    assert.equal(drafts.get(wb.targetKey(boundTask)).text, 'pending task note');
    assert.equal(drafts.get('thread:msg-42').text, 'chat note');
    drafts.dispose();

    // Dynamic plugin-owned /tasks (pageHook.parseSlashArgs) and /task (slashAliases) routing + disable gating.
    const hooks = new Map<string, import('../index.ts').WorkbenchPageRuntimeHook>([
      [
        'tasks',
        {
          id: 'tasks',
          parseSlashArgs: (raw) => (raw.trim() === 'explore' ? { tab: 'explore' } : { focus: raw.trim() }),
          detailReplyCommandId: 'tasks.reply',
        },
      ],
    ]);
    const pluginAliases = [
      {
        plugin: 'tasks',
        spec: {
          slash: 'task',
          title: '/task',
          commandId: 'tasks.create',
          description: 'Open task-<id> or quick-create a task',
          icon: 'plus',
          parseArgs: (raw: string) => (raw.trim().startsWith('task-') ? { task: raw.trim() } : { title: raw.trim() }),
        },
      },
    ];
    const activeAliases = shellMod.buildWorkbenchSlashAliases(TEST_PAGES, hooks, pluginAliases, []);
    const tasksAlias = activeAliases.find((a) => a.slash === 'tasks');
    const taskAlias = activeAliases.find((a) => a.slash === 'task');
    assert.equal(tasksAlias?.commandId, 'workbench.view.tasks');
    assert.equal(tasksAlias?.requiresPlugin, 'tasks');
    assert.deepEqual(tasksAlias?.parseArgs?.(' explore '), { tab: 'explore' });
    assert.equal(taskAlias?.commandId, 'tasks.create');
    assert.equal(taskAlias?.requiresPlugin, 'tasks');
    assert.deepEqual(taskAlias?.parseArgs?.('task-185'), { task: 'task-185' });
    const disabledAliases = shellMod.buildWorkbenchSlashAliases(TEST_PAGES, hooks, pluginAliases, ['tasks']);
    assert.equal(disabledAliases.some((a) => a.slash === 'tasks' || a.slash === 'task'), false);

    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    const aliasBlock = shellSrc.match(/const CORE_SLASH_ALIASES[\s\S]*?\n\];/)?.[0] ?? '';
    assert.equal(aliasBlock.includes("slash: 'task'"), false, 'CORE_SLASH_ALIASES stays free of plugin /task');
    assert.equal(wb.WORKBENCH_TASK_TARGET_EVENT, 'imp-workbench-task-target');

    // Outbox round-trip and fallback HTTP commitReply payload for task target.
    const { signal } = await import('@imp/core/reactive');
    const enqueued: Array<Record<string, unknown>> = [];
    const fakeState = {
      outbox: signal([]),
      enqueue: async (tx: Record<string, unknown>) => {
        const entry = { ...tx, status: 'queued', createdMs: 123, attempts: 0 };
        enqueued.push(entry);
        return entry;
      },
    };
    const entry = await wb.enqueueReplySend(fakeState as never, {
      target: boundTask,
      body: 'Reply on task',
      mentions: ['agent:w1'],
      attachments: [],
    });
    const rec = wb.outboxEntryToReplyRecord(entry as never);
    assert.deepEqual(rec?.target, boundTask);

    let postedBody: Record<string, unknown> | null = null;
    const backend = wb.createHttpWorkbenchBackend({
      fetch: async (_url: string, init?: RequestInit) => {
        postedBody = JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>;
        return new Response(JSON.stringify({ ok: true, message: { id: 'msg-901' }, seq: 7 }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    } as never);
    const out = await backend.commitReply({
      clientOpId: 'op-task-1',
      target: boundTask,
      body: 'Reply on task',
      mentions: [],
      attachments: [],
    });
    assert.equal(out.ok, true);
    assert.equal(postedBody?.['node_id'], 'task-185');
    assert.equal(postedBody?.['thread_id'], 'msg-900');
    assert.equal('source_view' in (postedBody ?? {}), false);

    // task-393: reply.send outbox + executor + commitReply preserve canonical sourceView and reject malformed slugs.
    const svEntry = await wb.enqueueReplySend(fakeState as never, {
      target: boundTask,
      body: 'Reply from custom view',
      mentions: [],
      attachments: [],
      sourceView: 'v_ops-1',
    } as never);
    const svRec = wb.outboxEntryToReplyRecord(svEntry as never) as { sourceView?: string } | null;
    assert.equal(svRec?.sourceView, 'v_ops-1');
    const exec = wb.createReplySendExecutor({
      getLastSeq: () => 7,
      commit: (r) => backend.commitReply({
        clientOpId: r.clientOpId,
        target: r.target,
        body: r.body,
        mentions: r.mentions,
        attachments: r.attachments,
        ...((r as { sourceView?: string }).sourceView !== undefined
          ? { sourceView: (r as { sourceView?: string }).sourceView }
          : {}),
      } as never),
    });
    const execCtx = { storeId: 'default', signal: new AbortController().signal, getBlob: async () => null, resolveId: (id: string) => id };
    const execOk = await exec(svEntry as never, execCtx as never);
    assert.equal(execOk.ok, true);
    assert.equal(postedBody?.['source_view'], 'v_ops-1');

    for (const bad of ['', ' ', 'Settings', 'class:foo', 'view:class:foo', 'a/b', 'settings?t=1', 'ops-', 'constructor']) {
      await assert.rejects(() => wb.enqueueReplySend(fakeState as never, {
        target: boundTask, body: 'bad', mentions: [], attachments: [], sourceView: bad,
      } as never));
      const badEntry = {
        ...(svEntry as Record<string, unknown>),
        action: { kind: 'reply.send', payload: { target: { kind: 'omni' }, body: 'bad', mentions: [], attachments: [], sourceView: bad } },
      };
      assert.equal(wb.outboxEntryToReplyRecord(badEntry as never), null);
      const badExec = await exec(badEntry as never, execCtx as never);
      assert.equal(badExec.ok, false);
      assert.equal((badExec as { kind?: string }).kind, 'validation');
      const badCommit = await backend.commitReply({
        clientOpId: 'op-bad-sv', target: boundTask, body: 'bad', mentions: [], attachments: [], sourceView: bad,
      } as never);
      assert.equal(badCommit.ok, false);
      assert.equal((badCommit as { retryable?: boolean }).retryable, false);
    }

    // dedupeStoreOmniboxProviders drops *.omnibox.store duplicates surfaced by *.omnibox once per query signal.
    let taskQueries = 0;
    let modelQueries = 0;
    const wrapped = wb.dedupeStoreOmniboxProviders([
      {
        id: 'swarm.omnibox.store',
        triggers: ['?'],
        query: () => [
          { id: 'swarm.store:task-1', label: 'Task 1 (dup)', category: 'Tasks' },
          { id: 'swarm.store:msg-9', label: 'Chat msg', category: 'Messages' },
          { id: 'swarm.store:task-2', label: 'Task 2 (only in store)', category: 'Tasks' },
        ],
      },
      {
        id: 'tasks.omnibox',
        triggers: ['?'],
        query: () => {
          taskQueries += 1;
          return [{ id: 'tasks.item:task-1', label: 'Task 1', category: 'Tasks' }];
        },
      },
      {
        id: 'models.omnibox.models',
        triggers: ['?'],
        query: () => {
          modelQueries += 1;
          return [{ id: 'models.item:msg-9', label: 'Unrelated provider', category: 'Models' }];
        },
      },
    ]);
    const qAc = new AbortController();
    const qCtx = { trigger: '?' as const, query: 'task', target: null, signal: qAc.signal };
    const swarmRes = await wrapped[0]!.query(qCtx);
    const tasksRes = await wrapped[1]!.query(qCtx);
    assert.equal(taskQueries, 1, 'tasks.omnibox queried once per (signal, trigger, query)');
    assert.equal(modelQueries, 0, 'non-*.omnibox provider is not queried during store dedup');
    assert.deepEqual(swarmRes.map((i) => i.id), ['swarm.store:msg-9', 'swarm.store:task-2']);
    assert.deepEqual(tasksRes.map((i) => i.id), ['tasks.item:task-1']);

    // Unwind transitions preserve tab and active filters across task -> focus -> parent -> root.
    const filterStore = wb.createWorkbenchViewFilterStore({
      state: { local: (_s: string, _k: string, fb: unknown) => signal(fb) } as never,
      instanceId: 'inst-m23',
      getPrincipal: () => 'human:owner',
      pages: TEST_PAGES,
    });
    const start = wb.parseWorkbenchParams(
      new URLSearchParams('view=tasks&tab=explore&focus=task-child&task=task-leaf&scope=ui&status=blocked&filter=needs_you&q=dag'),
      TEST_PAGES,
    );
    const step1 = filterStore.resolveTransition(start, { view: 'tasks', task: '' }).next;
    assert.equal(step1['task'], '');
    assert.equal(step1['focus'], 'task-child');
    assert.equal(step1['tab'], 'explore');
    assert.equal(step1['scope'], 'ui');
    assert.equal(step1['status'], 'blocked');
    assert.equal(step1['filter'], 'needs_you');
    assert.equal(step1['q'], 'dag');
    const step2 = filterStore.resolveTransition(step1, { view: 'tasks', focus: 'task-parent' }).next;
    assert.equal(step2['focus'], 'task-parent');
    const step3 = filterStore.resolveTransition(step2, { view: 'tasks', focus: '' }).next;
    assert.equal(step3['focus'], '');
    assert.equal(step3['tab'], 'explore');
    assert.equal(step3['scope'], 'ui');
  });

  it('matches the shared cross-language @mention parity corpus in omnibox extractMentions in O(n) time', () => {
    interface ParityCase {
      readonly name: string;
      readonly text: string;
      readonly mentions: readonly string[];
      readonly suppressed: readonly string[];
    }
    const corpusPath = resolve(REPO_ROOT, 'packages/swarm/tests/fixtures/mention_parity_corpus.json');
    const cases = JSON.parse(readFileSync(corpusPath, 'utf8')) as readonly ParityCase[];
    assert.ok(cases.length >= 15);

    for (const c of cases) {
      // `omnibox.ts:extractMentions` (which drives outbound composer `mentions` / `body.to`).
      const got = wb.extractMentions(c.text);
      assert.deepEqual(got, c.mentions, `${c.name}: omnibox extractMentions parity`);
      const allLower = new Set(got.map((m) => m.toLowerCase()));
      for (const miss of c.suppressed) {
        const h = miss.toLowerCase();
        assert.equal(allLower.has(h), false, `${c.name}: suppressed '${h}' leaked`);
      }
    }

    // Non-`role:` namespaced `@ns:id` tokens do not pollute outbound `to`.
    assert.deepEqual(
      wb.extractMentions('ping @agent:foo @human:alice @user:foo and @keep:'),
      ['keep'],
    );
    assert.deepEqual(wb.extractMentions('ping @user:foo'), []);

    // Linear O(n) adversarial inputs across `extractMentions`.
    const variedTicks = Array.from({ length: 220 }, (_, k) => `${'`'.repeat(k + 1)} `).join('');
    const adversarial: ReadonlyArray<readonly [string, string]> = [
      ['unclosed_code_10k', `${'<code>'.repeat(10_000)} @keep`],
      ['unclosed_widget_quoted_gt_5k', `${'<html-widget title="a>b">'.repeat(5_000)} @keep`],
      ['unclosed_script_10k', `${'<script>'.repeat(10_000)} @keep`],
      ['deep_nested_code_5k', `${'<code>'.repeat(5_000)}@drop${'</code>'.repeat(5_000)} @keep`],
      ['unclosed_attr_quotes_10k', `${'<code a="'.repeat(10_000)} @keep`],
      ['unclosed_many_attrs_10k', `<html-widget ${'a=">" '.repeat(10_000)} @keep`],
      ['alt_quote_chain_code_8k', `${`<code a='"x' b="`.repeat(8_000)} @keep`],
      ['alt_quote_chain_nested_pre_8k', `<code>${`<pre a='"x' b="`.repeat(8_000)} @keep`],
      ['alt_quote_chain_closed_pre_8k', `<code>${`<pre a='"x' b="`.repeat(8_000)}"> @keep`],
      ['alt_quote_chain_unclosed_script_8k', `<code>${`<script a='"x' b="`.repeat(8_000)}"> @keep`],
      ['tilde_multiline_no_tick_80k', `~\n${'a\n'.repeat(80_000)}@keep`],
      ['tilde_multiline_utf16_trailing_tick_80k', `~\n${'🎉\n'.repeat(80_000)}\`@drop\` @keep`],
      ['varied_unclosed_backticks', `${variedTicks}@keep`],
      ['dense_url_at_tokens_10k', `https://ex.test/${'(@drop)'.repeat(10_000)} @keep`],
    ];
    const t0 = performance.now();
    for (const [label, payload] of adversarial) {
      assert.deepEqual(wb.extractMentions(payload), ['keep'], `adversarial ${label}`);
    }
    const elapsedMs = performance.now() - t0;
    assert.ok(elapsedMs < 1_500, `adversarial O(n) scan exceeded budget: ${elapsedMs.toFixed(1)}ms`);
  });

  it('filterScopedDeltaOps matches all 10 canonical SyncDeltaOp kinds with tag/event prefix & node: normalization (P1-1)', async () => {
    const { normalizeScopedDeltaFilter, filterScopedDeltaOps } = await import('../dist/shell.js');
    type Op = import('@imp/core/state').SyncDeltaOp;
    const mkPut = (id: string, tags: string[]): Op => ({
      kind: 'put_node', node: { id, tags, owner: 'human:a', body: {}, version: 1, updated_at: 1 },
    });

    // 1. All 10 SyncDeltaOp variants + case-insensitive & trailing-`:` tag-namespace + `node:` handle normalization.
    const tf = normalizeScopedDeltaFilter({
      prefixes: ['node:task:', 'task-'],
      excludePrefixes: ['node:agent:'],
      tags: ['Task', 'task_proposal', 'WAITING:', 'attention:', 'approval', 'review', 'decision'],
      excludeTags: ['Internal:'],
      tables: ['tool_access_requests', 'flywheel_triage'],
      edgeKinds: ['blocks'],
      eventKinds: ['task.', 'approval.requested'],
    });
    const allOps: Op[] = [
      mkPut('agent:w1', ['actor', 'agent']), // drop (excluded prefix)
      mkPut('agent:w2', ['task']), // drop (excludePrefixes overrides tags)
      mkPut('card-1', ['TASK', 'status:todo']), // keep (case-insensitive tag)
      mkPut('prop-1', ['task_proposal']), // keep (exact tag)
      mkPut('card-2', ['task', 'internal:secret']), // drop (excludeTags prefix)
      mkPut('msg-7', ['message', 'Waiting:Human']), // keep (trailing-`:` tag namespace, case-insensitive)
      { kind: 'patch_node', id: 'task:42', patch: { title: 'x' }, version: 2, updated_at: 2 }, // keep (prefix)
      { kind: 'patch_node', id: 'agent:w1', patch: { hb: 1 }, version: 2, updated_at: 2 }, // drop (excluded prefix)
      { kind: 'patch_node', id: 'card-1', patch: { title: 'y' }, version: 3, updated_at: 3 }, // keep (tagless conservative)
      { kind: 'set_tags', id: 'msg-8', tags: ['message', 'attention:alice'], delta: ['attention:alice'], version: 2, updated_at: 4 }, // keep
      { kind: 'set_tags', id: 'msg-8', tags: ['message'], delta: ['waiting:human'], version: 3, updated_at: 5 }, // keep (removed delta!)
      { kind: 'set_tags', id: 'msg-9', tags: ['message'], delta: ['pinned'], version: 2, updated_at: 5 }, // drop
      { kind: 'delete_node', id: 'card-1', tags: ['task'], version: 4 }, // keep (inline pre-delete tags)
      { kind: 'delete_node', id: 'note-1', tags: ['note'], version: 2 }, // drop (inline non-matching tags)
      { kind: 'delete_node', id: 'bare-1', tags: [], version: 2 }, // drop (inline empty tags)
      { kind: 'delete_node', id: 'legacy-1', version: 2 }, // keep (legacy omitted tags -> conservative)
      { kind: 'put_edge', edge: { src: 'm1', dst: 'node:task:42', kind: 'about', created_at: 6 } }, // keep (`node:` stripped on dst!)
      { kind: 'put_edge', edge: { src: 'c1', dst: 'node:c2', kind: 'blocks', created_at: 6 } }, // keep (`edgeKinds`)
      { kind: 'put_edge', edge: { src: 'm1', dst: 'node:agent:w1', kind: 'about', created_at: 6 } }, // drop (excluded dst)
      { kind: 'delete_edge', src: 'm1', dst: 'node:task-9', edgeKind: 'about' }, // keep (`node:` stripped on dst!)
      { kind: 'delete_edge', src: 'c1', dst: 'node:c2' }, // keep (untyped delete with `edgeKinds`)
      { kind: 'table_put', row: { table: 'tool_access_requests', pk: 'r1', fields: {}, version: 1 } }, // keep
      { kind: 'table_put', row: { table: 'quota_usage', pk: 'q1', fields: {}, version: 1 } }, // drop
      { kind: 'table_patch', table: 'flywheel_triage', pk: 'ft1', fields: { state: 'open' }, version: 2 }, // keep
      { kind: 'table_delete', table: 'tool_access_requests', pk: 'r1' }, // keep
      { kind: 'table_delete', table: 'other_tbl', pk: 'o1' }, // drop
      { kind: 'emit_event', eventKind: 'task.assigned', target: 'card-1' }, // keep (prefix eventKind)
      { kind: 'emit_event', eventKind: 'approval.requested', target: 'req-1' }, // keep (exact eventKind)
      { kind: 'emit_event', eventKind: 'presence.tick', target: 'agent:w1' }, // drop
    ];
    const kept = filterScopedDeltaOps(allOps, tf);
    assert.deepEqual(
      kept.map((o) =>
        o.kind === 'put_node' ? `put:${o.node.id}`
          : o.kind === 'patch_node' ? `patch:${o.id}`
          : o.kind === 'set_tags' ? `tags:${o.id}:${o.delta?.[0] ?? ''}`
          : o.kind === 'delete_node' ? `del:${o.id}`
          : o.kind === 'put_edge' ? `edge+:${o.edge.dst}:${o.edge.kind}`
          : o.kind === 'delete_edge' ? `edge-:${o.dst}:${o.edgeKind ?? '*'}`
          : o.kind === 'table_put' ? `row+:${o.row.table}:${o.row.pk}`
          : o.kind === 'table_patch' ? `row~:${o.table}:${o.pk}`
          : o.kind === 'table_delete' ? `row-:${o.table}:${o.pk}`
          : `ev:${o.eventKind}:${o.target}`),
      [
        'put:card-1', 'put:prop-1', 'put:msg-7',
        'patch:task:42', 'patch:card-1',
        'tags:msg-8:attention:alice', 'tags:msg-8:waiting:human',
        'del:card-1', 'del:legacy-1',
        'edge+:node:task:42:about', 'edge+:node:c2:blocks',
        'edge-:node:task-9:about', 'edge-:node:c2:*',
        'row+:tool_access_requests:r1', 'row~:flywheel_triage:ft1', 'row-:tool_access_requests:r1',
        'ev:task.assigned:card-1', 'ev:approval.requested:req-1',
      ],
    );
    assert.equal(kept.every((o) => typeof o.kind === 'string' && !('op' in o)), true, 'preserves canonical SyncDeltaOp verbatim');

    // 2. Waiting, Views, and Diff caller filters match their real domain events and drop agent heartbeats.
    const wf = normalizeScopedDeltaFilter({
      prefixes: ['task:', 'msg:', 'post-'],
      excludePrefixes: ['presence:', 'heartbeat:'],
      tags: ['waiting:', 'attention:', 'task', 'task_proposal'],
      edgeKinds: ['awaits'],
      eventKinds: ['wait.'],
    });
    assert.equal(filterScopedDeltaOps([mkPut('agent:w1', ['actor', 'agent'])], wf).length, 0, 'plain agent heartbeat dropped');
    assert.equal(filterScopedDeltaOps([mkPut('agent:w1', ['actor', 'agent', 'waiting:human'])], wf).length, 1, 'agent entering waiting:* kept');
    assert.equal(filterScopedDeltaOps([
      { kind: 'set_tags', id: 'agent:w1', tags: ['actor', 'agent'], delta: ['waiting:human'], version: 5, updated_at: 9 },
    ], wf).length, 1, 'agent leaving waiting:* kept');

    const vf = normalizeScopedDeltaFilter({
      prefixes: ['vc_', 'vi_', 'vrev_', 'vdel_'],
      excludePrefixes: ['agent:', 'blob:', 'lock-', 'state:'],
      tags: ['view_class', 'view_instance', 'view_revision', 'view_deletion_journal', 'view:'],
      tables: ['plugins'],
      edgeKinds: ['instance_of', 'placed_in'],
      eventKinds: ['view.', 'block_catalog.updated'],
    });
    assert.equal(filterScopedDeltaOps([
      { kind: 'emit_event', eventKind: 'view.instance.created', target: 'vi_1' },
      { kind: 'emit_event', eventKind: 'view.class.saved', target: 'swarm.feed' },
      { kind: 'emit_event', eventKind: 'view.journal.recovered', target: 'vdel_1' },
      { kind: 'emit_event', eventKind: 'block_catalog.updated', target: 'catalog' },
      { kind: 'table_patch', table: 'plugins', pk: 'views', fields: { enabled: 1 }, version: 2 },
      { kind: 'emit_event', eventKind: 'table.put', target: 'plugins:tasks', payload: { table: 'plugins', pk: 'tasks' } },
      { kind: 'emit_event', eventKind: 'table.patch', target: 'agent:plugin-row', payload: { table: 'plugins', pk: 'swarm', fields: ['enabled'] } },
      { kind: 'emit_event', eventKind: 'table.put', target: 'quota_snapshots:q1', payload: { table: 'quota_snapshots', pk: 'q1' } },
      { kind: 'emit_event', eventKind: 'table.patch', target: 'models:m1', payload: { table: 'models', pk: 'm1', fields: ['enabled'] } },
      mkPut('agent:w1', ['actor', 'agent']),
    ], vf).length, 7);

    const df = normalizeScopedDeltaFilter({
      prefixes: ['dcmt-', 'drev:', 'dtour:', 'dprog:'],
      excludePrefixes: ['agent:'],
      tags: ['diff_review', 'diff_comment', 'diff_tour', 'diff_progress'],
      eventKinds: ['diff.'],
    });
    assert.equal(filterScopedDeltaOps([
      { kind: 'emit_event', eventKind: 'diff.comment.resolved', target: 'change-1' },
      mkPut('dcmt-9', ['diff_comment']),
      mkPut('agent:w1', ['actor', 'agent']),
    ], df).length, 2);

    // Unhydrated `table.put` / `table.patch` / `table.deleted` ops converted to `emit_event` when
    // `shouldHydrate` declines still match `tables` filters (including `agent:`-prefixed targets)
    // and never leak unsubscribed tables.
    const utFilter = normalizeScopedDeltaFilter({
      excludePrefixes: ['agent:'],
      tables: ['tool_access_requests', 'flywheel_triage', 'models', 'quota_profiles', 'agents', 'plugins'],
    });
    assert.deepEqual(
      filterScopedDeltaOps([
        { kind: 'emit_event', eventKind: 'table.put', target: 'models:m-1', payload: { table: 'models', pk: 'm-1' } },
        { kind: 'emit_event', eventKind: 'table.patch', target: 'quota_profiles:qp-1', payload: { table: 'quota_profiles', pk: 'qp-1', fields: ['limit'] } },
        { kind: 'emit_event', eventKind: 'table.patch', target: 'agent:worker-1', payload: { table: 'agents', pk: 'agent:worker-1', fields: ['status'] } },
        { kind: 'emit_event', eventKind: 'table.put', target: 'plugins:tasks', payload: { table: 'plugins', pk: 'tasks' } },
        { kind: 'emit_event', eventKind: 'table.deleted', target: 'flywheel_triage:ft-1', payload: { table: 'flywheel_triage', pk: 'ft-1' } },
        { kind: 'emit_event', eventKind: 'table.put', target: 'usage_events:u-1', payload: { table: 'usage_events', pk: 'u-1' } },
        { kind: 'emit_event', eventKind: 'table.put', target: 'models:no-payload' },
      ], utFilter).map((o) => `${o.kind === 'emit_event' ? `${o.eventKind}:${String(o.payload?.['table'])}` : o.kind}`),
      [
        'table.put:models',
        'table.patch:quota_profiles',
        'table.patch:agents',
        'table.put:plugins',
        'table.deleted:flywheel_triage',
      ],
    );
  });

  it('normalizeStaticShellViewPath rewrites single-segment static-shell alias paths and preserves non-alias paths', async () => {
    const { normalizeStaticShellViewPath } = await import('../dist/shell.js');
    assert.equal(normalizeStaticShellViewPath('/guardrails', '', ''), '/?view=guardrails');
    assert.equal(
      normalizeStaticShellViewPath('/guardrails', '?layout=mvp&token=tok&view=old&window=24h&focus=slot-a', '#s1'),
      '/?view=guardrails&window=24h&focus=slot-a#s1',
    );
    assert.equal(
      normalizeStaticShellViewPath('/imp/guardrails', '?window=5m', '', '/imp'),
      '/imp/?view=guardrails&window=5m',
    );
    assert.equal(
      normalizeStaticShellViewPath('/imp/settings', '', '', '/imp/'),
      '/imp/?view=settings',
    );
    for (const [pn, base] of [
      ['/', ''],
      ['/shell.html', ''],
      ['/index.html', ''],
      ['/__gallery', ''],
      ['/offline/deep/link', ''],
      ['/Guardrails', ''],
      ['/imp', '/imp'],
      ['/imp/', '/imp'],
      ['/imp/shell.html', '/imp'],
      ['/guardrails', '/imp'],
    ] as const) {
      assert.equal(normalizeStaticShellViewPath(pn, '', '', base), null, `expected null for ${pn} (base=${base})`);
    }
  });

  it('deltaOpTableName extracts table names for hydrated and unhydrated table delta ops', async () => {
    const { deltaOpTableName } = await import('../dist/shell.js');
    assert.equal(deltaOpTableName({ kind: 'table_put', row: { table: 'models', pk: 'm1', fields: {} } }), 'models');
    assert.equal(deltaOpTableName({ kind: 'table_patch', table: 'quota_profiles', pk: 'p1', fields: {} }), 'quota_profiles');
    assert.equal(deltaOpTableName({ kind: 'table_delete', table: 'agents', pk: 'a1' }), 'agents');
    assert.equal(
      deltaOpTableName({ kind: 'emit_event', eventKind: 'table.put', target: 'models:m2', payload: { table: 'models', pk: 'm2' } }),
      'models',
    );
    assert.equal(
      deltaOpTableName({ kind: 'emit_event', eventKind: 'table.patch', target: 'plugins:1', payload: { table: 'plugins', pk: 1 } }),
      'plugins',
    );
    assert.equal(
      deltaOpTableName({ kind: 'emit_event', eventKind: 'table.put', target: 'models', payload: { table: 'models' } }),
      '',
    );
    assert.equal(
      deltaOpTableName({ kind: 'emit_event', eventKind: 'table.put', target: 'models', payload: { table: 42, pk: 'm2' } }),
      '',
    );
    assert.equal(
      deltaOpTableName({ kind: 'emit_event', eventKind: 'quota.updated', target: 'quota', payload: { table: 'models', pk: 'm2' } }),
      '',
    );
    assert.equal(deltaOpTableName({ kind: 'delete_node', id: 'n1' }), '');
  });

  it('M0.4: mergeSettingsSchemaAndValues losslessly reconstructs values, userDefaults, locks, secrets, and parent objects', () => {
    const schema = {
      view: 'schema' as const,
      schemaHash: 'h1',
      sections: [
        {
          id: 'ui',
          title: 'UI',
          enabledField: { path: 'plugins.ui.enabled', title: 'Enabled', defaultValue: true },
          fields: [
            { path: 'ui.theme', title: 'Theme', defaultValue: 'default' },
            { path: 'ui.hot_reload', title: 'Hot reload', defaultValue: true },
            { path: 'ui.port', title: 'Port', defaultValue: 7700 },
            { path: 'ui.feedback', title: 'Feedback', defaultValue: {} },
            { path: 'ui.feedback.channel', title: 'Channel', defaultValue: '' },
            { path: 'ui.feedback.nested', title: 'Nested', defaultValue: { keep: 1 } },
            { path: 'ui.feedback.nested.y', title: 'Nested Y', defaultValue: 0 },
            { path: 'ui.feedback.__proto__', title: 'Unsafe', defaultValue: '' },
            { path: 'gemini.api_key', title: 'Key', secret: true },
            { path: 'openai.api_key', title: 'Key2', secret: true },
          ],
        },
      ],
    } as unknown as Parameters<typeof settingsMod.mergeSettingsSchemaAndValues>[0];
    const nestedInput = { keep: 1 };
    const values = {
      view: 'values' as const,
      schemaHash: 'h1',
      file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'b1' },
      pendingRestartKeys: ['ui.port'],
      allowRestart: true,
      values: {
        ui: { theme: 'warm-paper', port: 7711 },
        'ui.feedback': {
          ...JSON.parse('{"channel":"feedback","__proto__":{"polluted":1}}'),
          nested: nestedInput,
        },
        'ui.feedback.nested': { y: 42 },
      },
      meta: {
        'ui.port': { source: 'cli' as const, modified: false, locked: true, sourceLabel: '--ui-port', pendingRestart: true },
        'gemini.api_key': { source: 'user' as const, modified: true, secretState: { configured: true, source: 'user' as const } },
      },
      // Ordinals: 0=enabledField, 1=theme, 2=hot_reload, 3=port, 4=ui.feedback (derived parent)
      userDefaults: [2, 4],
      unmodeledSections: ['custom_extra'],
    } as unknown as Parameters<typeof settingsMod.mergeSettingsSchemaAndValues>[1];

    assert.equal(settingsMod.mergeSettingsSchemaAndValues({ ...schema, schemaHash: 'h2' }, values), null);
    const merged = settingsMod.mergeSettingsSchemaAndValues(schema, values);
    assert.ok(merged);
    assert.deepEqual(merged.pendingRestartKeys, ['ui.port']);
    assert.deepEqual(merged.unmodeledSections, ['custom_extra']);
    const sec = merged.sections[0]!;
    assert.equal(sec.enabledField?.effectiveValue, true);
    assert.equal(sec.enabledField?.source, 'default');
    const byPath = new Map(sec.fields.map((f) => [f.path, f]));
    assert.equal(byPath.get('ui.theme')?.effectiveValue, 'warm-paper');
    assert.equal(byPath.get('ui.theme')?.userValue, 'warm-paper');
    assert.equal(byPath.get('ui.theme')?.source, 'user');
    assert.equal(byPath.get('ui.hot_reload')?.effectiveValue, true);
    assert.equal(byPath.get('ui.hot_reload')?.source, 'user');
    assert.equal(byPath.get('ui.hot_reload')?.modified, true);
    assert.equal(byPath.get('ui.port')?.effectiveValue, 7711);
    assert.equal(byPath.get('ui.port')?.locked, true);
    assert.equal(byPath.get('ui.port')?.lockReason, 'Set by --ui-port');
    assert.equal(byPath.get('ui.port')?.pendingRestart, true);
    assert.equal(byPath.get('ui.port')?.userValue, undefined);
    assert.equal(Object.prototype.hasOwnProperty.call(values.values['ui.feedback'], '__proto__'), true);
    assert.deepEqual(byPath.get('ui.feedback')?.effectiveValue, { channel: 'feedback', nested: { keep: 1, y: 42 } });
    assert.equal((byPath.get('ui.feedback')?.effectiveValue as Record<string, unknown>)['polluted'], undefined);
    assert.equal(({} as Record<string, unknown>)['polluted'], undefined);
    assert.deepEqual(nestedInput, { keep: 1 }, 'intermediate object effectiveValue must not be mutated in place');
    assert.deepEqual(byPath.get('ui.feedback.nested')?.effectiveValue, { keep: 1 });
    assert.deepEqual(schema.sections[0]!.fields[5]!.defaultValue, { keep: 1 });
    assert.deepEqual(byPath.get('gemini.api_key')?.secretState, { configured: true, source: 'user' });
    assert.equal('effectiveValue' in (byPath.get('gemini.api_key') ?? {}), false);
    assert.equal('secret' in (byPath.get('gemini.api_key') ?? {}), false);
    assert.deepEqual(byPath.get('openai.api_key')?.secretState, { configured: false, source: 'none' });
  });

  it('[task-399] scopes omnibox route to composer page, parses/validates channel overrides fail-closed, and round-trips reply.send channel', async () => {
    const pagesMod = await import('../pages.ts');
    const omniMod = await import('../omnibox.ts');
    const { signal } = await import('@imp/core/reactive');

    // 1. Canonical channel ID validation & normalization (main, user, imp::*, proto/malformed rejected).
    assert.equal(pagesMod.DEFAULT_COMPOSER_CHANNEL, 'main');
    assert.equal(pagesMod.normalizeChannelId('MAIN'), 'main');
    assert.equal(pagesMod.normalizeChannelId(' >Ops '), 'ops');
    assert.equal(pagesMod.normalizeChannelId('channel:IMP::Flywheel'), 'imp::flywheel');
    assert.equal(pagesMod.normalizeChannelId('#design_2'), 'design_2');
    assert.equal(pagesMod.isCanonicalChannelId('imp::flywheel'), true);
    assert.equal(pagesMod.isCanonicalChannelId('Ops'), false);
    for (const bad of ['', ' ', '>', 'channel:', '>>ops', 'channel:channel:ops', 'imp::', 'ops-', '-ops', 'ops/bad', 'a b', '__proto__', 'constructor', 'prototype', 'a'.repeat(65)]) {
      assert.equal(pagesMod.normalizeChannelId(bad), null, `expected null for ${JSON.stringify(bad)}`);
    }
    assert.equal(pagesMod.parseOptionalChannelId(undefined), undefined);
    assert.equal(pagesMod.parseOptionalChannelId(null), undefined);
    assert.equal(pagesMod.parseOptionalChannelId('   '), undefined);
    assert.equal(pagesMod.parseOptionalChannelId(' >IMP::Ops '), 'imp::ops');
    for (const bad of ['>', 'channel:', 'ops/bad', 'imp::', '__proto__', 42]) {
      assert.throws(() => pagesMod.parseOptionalChannelId(bad), `expected throw for ${JSON.stringify(bad)}`);
    }

    // 2. Generic composer route scoping (0 hardcoded sibling page IDs).
    const stream = pagesMod.normalizeWorkbenchPageInput({
      id: 'stream', plugin: 'comm', title: 'Stream', icon: 'message-circle',
      layout: 'split', widget: 'comm.feed', detailWidget: 'comm.thread',
      detailParam: 'thread', scopeParam: 'channel', params: ['channel', 'thread', 'q'],
    })!;
    const board = pagesMod.normalizeWorkbenchPageInput({
      id: 'board', plugin: 'work', title: 'Board', icon: 'check-square',
      layout: 'split', widget: 'work.list', detailWidget: 'work.detail',
      detailParam: 'task', params: ['task', 'q'],
    })!;
    const custom = pagesMod.normalizeWorkbenchPageInput({
      id: 'v_custom', plugin: 'ext', title: 'Custom', icon: 'grid',
      widget: 'ext.main', params: ['q'],
    })!;
    const reg = pagesMod.buildWorkbenchPageRegistry([pagesMod.SETTINGS_PAGE_DESCRIPTOR, pagesMod.DRAFTS_PAGE_DESCRIPTOR, stream, board, custom]);
    const comp = { targetPageId: 'stream', detailParam: 'thread', scopeParam: 'channel' };

    assert.deepEqual(
      shellMod.resolveComposerRouteScope({ view: 'stream', channel: 'ops', thread: 'msg-1' }, reg, comp),
      { onComposerPage: true, thread: 'msg-1', scopeParam: 'channel', scopeValue: 'ops', omniDraftKey: 'channel:ops', defaultChannel: 'ops' },
    );
    assert.deepEqual(
      shellMod.resolveComposerRouteScope({ view: 'stream', channel: 'main', thread: '' }, reg, comp),
      { onComposerPage: true, thread: '', scopeParam: 'channel', scopeValue: '', omniDraftKey: 'omni', defaultChannel: 'main' },
    );
    for (const other of ['board', 'settings', 'drafts', 'v_custom']) {
      assert.deepEqual(
        shellMod.resolveComposerRouteScope({ view: other, channel: 'imp::flywheel', thread: 'msg-1' }, reg, comp),
        { onComposerPage: false, thread: '', scopeParam: 'channel', scopeValue: '', omniDraftKey: 'omni', defaultChannel: 'main' },
        `hidden thread/channel must not leak onto ${other}`,
      );
    }

    // 3. Directive parsing: ><channel> <msg>, channel:<name> <msg>, context prefill, vs > Go & Markdown blockquotes.
    assert.deepEqual(omniMod.parseChannelDirective('>ops hello world'), {
      syntax: 'go', rawChannel: 'ops', channel: 'ops', hasSpace: true, matchStart: 0, matchEnd: 5, body: 'hello world', rest: 'hello world',
    });
    assert.deepEqual(omniMod.parseChannelDirective('>IMP::Flywheel  line1\nline2'), {
      syntax: 'go', rawChannel: 'IMP::Flywheel', channel: 'imp::flywheel', hasSpace: true, matchStart: 0, matchEnd: 16, body: 'line1\nline2', rest: 'line1\nline2',
    });
    assert.deepEqual(omniMod.parseChannelDirective('>ops'), {
      syntax: 'go', rawChannel: 'ops', channel: 'ops', hasSpace: false, matchStart: 0, matchEnd: 4, body: '', rest: '',
    });
    assert.deepEqual(omniMod.parseChannelDirective('CHANNEL:Main hi'), {
      syntax: 'prefix', rawChannel: 'Main', channel: 'main', hasSpace: true, matchStart: 0, matchEnd: 13, body: 'hi', rest: 'hi',
    });
    assert.deepEqual(omniMod.parseChannelDirective('channel:typo'), {
      syntax: 'prefix', rawChannel: 'typo', channel: 'typo', hasSpace: false, matchStart: 0, matchEnd: 12, body: '', rest: '',
    });
    assert.equal(omniMod.parseChannelDirective('>channel:ops hi')?.channel, null);
    assert.equal(omniMod.parseChannelDirective('channel:>ops hi')?.channel, null);
    assert.deepEqual(omniMod.parseChannelDirective('@alpha >ops ping', '@alpha '), {
      syntax: 'go', rawChannel: 'ops', channel: 'ops', hasSpace: true, matchStart: 7, matchEnd: 12, body: '@alpha ping', rest: 'ping',
    });
    assert.deepEqual(omniMod.parseChannelDirective('@alpha channel:ops ping', '@alpha '), {
      syntax: 'prefix', rawChannel: 'ops', channel: 'ops', hasSpace: true, matchStart: 7, matchEnd: 19, body: '@alpha ping', rest: 'ping',
    });
    assert.equal(omniMod.parseChannelDirective('@alpha >5', '@alpha '), null);
    for (const nonDir of ['', '>', '> ops', '> Theme', '> Settings', '> zzzz-quoted text', '> line 1\n> line 2', '>foo\n>bar', '>>ops hi', ' >ops hi', 'channel:', 'channel: please check', ' channel:ops hi', '`channel:ops` hi', 'hello >ops']) {
      assert.equal(omniMod.parseChannelDirective(nonDir), null, `must not parse as directive: ${JSON.stringify(nonDir)}`);
    }

    assert.equal(omniMod.extractGoChannelId('comm.go:channel:imp::flywheel'), 'imp::flywheel');
    assert.equal(omniMod.extractGoChannelId('workbench.target:channel:ops'), 'ops');
    assert.equal(omniMod.extractGoChannelId('go:view:settings'), null);
    assert.equal(omniMod.extractGoChannelId('comm.go:agent:alpha'), null);

    // 4. Pure send-route resolution (fail-closed unknown channels, non-composer main default, task/thread/override).
    const channels = [
      { id: 'main', label: 'main' },
      { id: 'ops', label: 'ops' },
      { id: 'imp::flywheel', label: 'imp::flywheel' },
    ];
    const threadTarget = wb.resolveOmniboxTarget('msg-9', false);
    const taskTarget = wb.resolveOmniboxTarget('msg-9', false, 'tk-4', 'msg-t4');
    const omniTarget = wb.resolveOmniboxTarget('', false);

    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: 'hi', target: threadTarget, view: 'v_custom', targetPageId: 'stream', channels }),
      { kind: 'send', target: omniTarget, rawBody: 'hi', channel: 'main' },
    );
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: 'hi', target: threadTarget, view: 'stream', targetPageId: 'stream', channels }),
      { kind: 'send', target: threadTarget, rawBody: 'hi' },
    );
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: 'hi', target: omniTarget, view: 'stream', targetPageId: 'stream', channels }),
      { kind: 'send', target: omniTarget, rawBody: 'hi' },
    );
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: 'hi', target: taskTarget, view: 'board', targetPageId: 'stream', channels }),
      { kind: 'send', target: taskTarget, rawBody: 'hi' },
    );
    // Dismissed task chip (omni target on board) defaults to main; explicit override beats open thread & task.
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: 'hi', target: wb.resolveOmniboxTarget('msg-9', true, 'tk-4', null), view: 'board', targetPageId: 'stream', channels }),
      { kind: 'send', target: omniTarget, rawBody: 'hi', channel: 'main' },
    );
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: '>MAIN root note', target: threadTarget, view: 'stream', targetPageId: 'stream', channels }),
      { kind: 'send', target: omniTarget, rawBody: 'root note', channel: 'main', channelOverride: 'main' },
    );
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: 'channel:IMP::Flywheel ship', target: taskTarget, view: 'board', targetPageId: 'stream', channels }),
      { kind: 'send', target: omniTarget, rawBody: 'ship', channel: 'imp::flywheel', channelOverride: 'imp::flywheel' },
    );
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: '', target: taskTarget, view: 'board', targetPageId: 'stream', channelOverride: 'ops', hasAttachments: true, channels }),
      { kind: 'send', target: omniTarget, rawBody: '', channel: 'ops', channelOverride: 'ops' },
    );
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: '>ops', target: omniTarget, view: 'board', targetPageId: 'stream', hasAttachments: true, channels }),
      { kind: 'send', target: omniTarget, rawBody: '', channel: 'ops', channelOverride: 'ops' },
    );
    assert.equal(
      omniMod.resolveOmniboxSendRoute({ rawValue: '>ops', target: omniTarget, view: 'board', targetPageId: 'stream', channels }).kind,
      'empty',
    );
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: 'channel:ops ', target: omniTarget, view: 'board', targetPageId: 'stream', channels }),
      { kind: 'promote', channel: { id: 'ops', label: 'ops' }, body: '' },
    );
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: '@alpha >ops ', target: omniTarget, view: 'board', targetPageId: 'stream', contextPrefill: '@alpha ', channels }),
      { kind: 'promote', channel: { id: 'ops', label: 'ops' }, body: '@alpha ' },
    );
    for (const bad of ['>typo hello', 'channel:typo hello', 'channel:typo', '>imp::missing hi', 'channel:ops/bad hi', '>channel:ops hi']) {
      const r = omniMod.resolveOmniboxSendRoute({ rawValue: bad, target: omniTarget, view: 'board', targetPageId: 'stream', channels });
      assert.equal(r.kind, 'error', `expected error for ${JSON.stringify(bad)}`);
      if (r.kind === 'error') assert.match(r.message, /Unknown channel/);
    }
    const staleChip = omniMod.resolveOmniboxSendRoute({
      rawValue: 'hello', target: omniTarget, view: 'board', targetPageId: 'stream', channelOverride: 'deleted', channels,
    });
    assert.equal(staleChip.kind, 'error');
    // Markdown blockquote with space after '>' sends literally to main off-composer.
    assert.deepEqual(
      omniMod.resolveOmniboxSendRoute({ rawValue: '> zzzz-quoted text', target: omniTarget, view: 'board', targetPageId: 'stream', channels }),
      { kind: 'send', target: omniTarget, rawBody: '> zzzz-quoted text', channel: 'main' },
    );

    // 5. Fallback reply.send outbox -> OutboxRecord -> createReplySendExecutor -> commitReply -> POST /api/reply.
    const fakeState = {
      outbox: signal([{ clientOpId: 'op-mk-ops', status: 'queued', ops: [], action: { kind: 'channel.create', payload: { name: 'ops' } } }]),
      enqueue: async (tx: Record<string, unknown>) => ({ ...tx, status: 'queued', createdAt: 456, attempts: 0 }),
    };
    const posted: Array<Record<string, unknown>> = [];
    const backend = wb.createHttpWorkbenchBackend({
      fetch: async (_url: string, init?: RequestInit) => {
        posted.push(JSON.parse(String(init?.body ?? '{}')) as Record<string, unknown>);
        return new Response(JSON.stringify({ ok: true, message: { id: 'msg-r1' }, seq: 9 }), {
          status: 200,
          headers: { 'content-type': 'application/json' },
        });
      },
    } as never);
    const exec = omniMod.createReplySendExecutor({
      getLastSeq: () => 9,
      commit: (r) => backend.commitReply({
        clientOpId: r.clientOpId,
        target: r.target,
        body: r.body,
        mentions: r.mentions,
        attachments: r.attachments,
        ...(r.channel !== undefined ? { channel: r.channel } : {}),
        ...(r.sourceView !== undefined ? { sourceView: r.sourceView } : {}),
      }),
    });

    const opsEntry = await omniMod.enqueueReplySend(fakeState as never, {
      target: omniTarget, body: 'to ops', mentions: [], attachments: [], channel: ' >OPS ', sourceView: 'v_custom',
    });
    assert.deepEqual(opsEntry.dependsOn, ['op-mk-ops']);
    assert.equal(omniMod.outboxEntryToReplyRecord(opsEntry)?.channel, 'ops');
    assert.equal((await exec(opsEntry, { signal: new AbortController().signal } as never)).ok, true);
    assert.equal(posted.at(-1)?.['channel'], 'ops');
    assert.equal(posted.at(-1)?.['source_view'], 'v_custom');

    const mainEntry = await omniMod.enqueueReplySend(fakeState as never, {
      target: omniTarget, body: 'to main', mentions: [], attachments: [], channel: 'MAIN', sourceView: 'settings',
    });
    assert.equal(mainEntry.dependsOn, undefined);
    assert.equal(omniMod.outboxEntryToReplyRecord(mainEntry)?.channel, 'main');
    assert.equal((await exec(mainEntry, { signal: new AbortController().signal } as never)).ok, true);
    assert.equal(posted.at(-1)?.['channel'], 'main');

    const fwEntry = await omniMod.enqueueReplySend(fakeState as never, {
      target: omniTarget, body: 'to fw', mentions: [], attachments: [], channel: 'channel:imp::flywheel',
    });
    assert.equal(omniMod.outboxEntryToReplyRecord(fwEntry)?.channel, 'imp::flywheel');
    assert.equal((await exec(fwEntry, { signal: new AbortController().signal } as never)).ok, true);
    assert.equal(posted.at(-1)?.['channel'], 'imp::flywheel');

    // Malformed channel rejected fail-closed across enqueueReplySend, normalizeReplyPayload, executor, and commitReply.
    for (const bad of ['>', 'channel:', 'ops/bad', 'imp::', '__proto__']) {
      await assert.rejects(() => omniMod.enqueueReplySend(fakeState as never, {
        target: omniTarget, body: 'bad', mentions: [], attachments: [], channel: bad,
      }));
      const badEntry = {
        ...opsEntry,
        action: { kind: 'reply.send', payload: { target: { kind: 'omni' }, body: 'bad', mentions: [], attachments: [], channel: bad } },
      };
      assert.equal(omniMod.outboxEntryToReplyRecord(badEntry as never), null);
      const badRes = await exec(badEntry as never, { signal: new AbortController().signal } as never);
      assert.equal(badRes.ok, false);
      if (!badRes.ok) assert.equal(badRes.kind, 'validation');
      const badCommit = await backend.commitReply({
        clientOpId: 'op-bad-ch', target: omniTarget, body: 'bad', mentions: [], attachments: [], channel: bad,
      });
      assert.equal(badCommit.ok, false);
      if (!badCommit.ok) assert.equal(badCommit.retryable, false);
    }
  });
  it('[task-418] resolves deferred composer and omnibox plugins generically from manifest metadata with G1/G8/settled gates', async () => {
    const pagesMod = await import('../pages.ts');
    const sha = 'a'.repeat(16);
    const url = (name: string): string => `/plugin-assets/${name}/${sha}/ui/dist/index.js`;
    const allow = (u: string): boolean => u.startsWith('/plugin-assets/');
    const mkPage = (input: Parameters<typeof pagesMod.normalizeWorkbenchPageInput>[0]) =>
      pagesMod.normalizeWorkbenchPageInput(input)!;

    const entries = [
      {
        name: 'workbench', sha16: sha, trust: 'first-party' as const, ring: 'ring1a' as const,
        entryUrl: url('workbench'), omnibox: { enabled: true },
        pages: [pagesMod.SETTINGS_PAGE_DESCRIPTOR, pagesMod.DRAFTS_PAGE_DESCRIPTOR],
      },
      {
        name: 'zeta_comm', sha16: sha, trust: 'first-party' as const, ring: 'ring1a' as const,
        entryUrl: url('zeta_comm'), omnibox: { enabled: true },
        pages: [mkPage({
          id: 'stream', plugin: 'zeta_comm', title: 'Stream', icon: 'message-circle',
          layout: 'split', widget: 'zeta_comm.feed', detailWidget: 'zeta_comm.thread',
          detailParam: 'thread', params: ['thread', 'q'],
        })],
      },
      {
        name: 'chan_only', sha16: sha, trust: 'first-party' as const, ring: 'ring1b' as const,
        entryUrl: url('chan_only'), omnibox: { enabled: false },
        pages: [mkPage({
          id: 'rooms', plugin: 'chan_only', title: 'Rooms', icon: 'inbox',
          layout: 'pane', widget: 'chan_only.rooms', scopeParam: 'channel', params: ['channel'],
        })],
      },
      {
        name: 'work', sha16: sha, trust: 'first-party' as const, ring: 'ring1a' as const,
        entryUrl: url('work'), omnibox: { enabled: true },
        pages: [mkPage({
          id: 'board', plugin: 'work', title: 'Board', icon: 'check-square',
          layout: 'split', widget: 'work.list', detailWidget: 'work.detail',
          detailParam: 'task', params: ['task'],
        })],
      },
      {
        name: 'quiet', sha16: sha, trust: 'first-party' as const, ring: 'ring1a' as const,
        entryUrl: url('quiet'), omnibox: { enabled: false },
        pages: [mkPage({ id: 'quiet', plugin: 'quiet', title: 'Quiet', icon: 'terminal', widget: 'quiet.main' })],
      },
      {
        name: 'framed_1p', sha16: sha, trust: 'first-party' as const, ring: 'ring1a' as const,
        entryUrl: url('framed_1p'), omnibox: { enabled: false },
        pages: [mkPage({
          id: 'fthread', plugin: 'framed_1p', title: 'F', icon: 'box', mode: 'frame',
          layout: 'split', frameUrl: `/plugin-assets/framed_1p/${sha}/ui/dist/p.js`,
          detailFrameUrl: `/plugin-assets/framed_1p/${sha}/ui/dist/d.js`,
          detailParam: 'thread', params: ['thread'],
        })],
      },
      {
        name: 'sandboxed_comm', sha16: sha, trust: 'sandboxed' as const, ring: 'ring2' as const,
        entryUrl: url('sandboxed_comm'), omnibox: { enabled: true },
        pages: [mkPage({
          id: 'sbx', plugin: 'sandboxed_comm', title: 'Sbx', icon: 'box',
          layout: 'split', widget: 'sandboxed_comm.f', detailWidget: 'sandboxed_comm.d',
          detailParam: 'thread', params: ['thread'],
        })],
      },
      {
        name: 'tainted_comm', sha16: sha, trust: 'first-party' as const, ring: 'ring1a' as const,
        tainted: true, entryUrl: url('tainted_comm'), omnibox: { enabled: true },
        pages: [mkPage({
          id: 'tnt', plugin: 'tainted_comm', title: 'Tnt', icon: 'box',
          scopeParam: 'channel', widget: 'tainted_comm.f', params: ['channel'],
        })],
      },
      {
        name: 'bad_url', sha16: sha, trust: 'first-party' as const, ring: 'ring1a' as const,
        entryUrl: 'https://evil.example/index.js', omnibox: { enabled: true },
        pages: [mkPage({
          id: 'bad', plugin: 'bad_url', title: 'Bad', icon: 'box',
          scopeParam: 'channel', widget: 'bad_url.f', params: ['channel'],
        })],
      },
    ];

    const resolveComp = (wb as Record<string, unknown>)['resolveDeferredComposerPlugins'] as (
      e: readonly unknown[], d: readonly string[], s: ReadonlySet<string>, ok: (u: string) => boolean,
    ) => readonly string[];
    const resolveOmni = (wb as Record<string, unknown>)['resolveDeferredOmniboxPlugins'] as (
      e: readonly unknown[], d: readonly string[], s: ReadonlySet<string>, ok: (u: string) => boolean,
    ) => readonly string[];
    assert.equal(typeof resolveComp, 'function', 'resolveDeferredComposerPlugins must be exported');
    assert.equal(typeof resolveOmni, 'function', 'resolveDeferredOmniboxPlugins must be exported');

    // Only eligible 1P module pages with split detailParam='thread' or scopeParam='channel' qualify (sorted).
    assert.deepEqual(resolveComp(entries, [], new Set(), allow), ['chan_only', 'zeta_comm']);
    // Disabled and already-settled (loaded or failed) plugins are excluded to prevent retry loops.
    assert.deepEqual(resolveComp(entries, ['chan_only'], new Set(), allow), ['zeta_comm']);
    assert.deepEqual(resolveComp(entries, ['chan_only'], new Set(['zeta_comm']), allow), []);
    assert.deepEqual(resolveComp(entries, ['chan_only', 'zeta_comm'], new Set(), allow), []);
    // Omnibox provider promotion honors [ui.omnibox].enabled === true, G1, disabled, and settled.
    assert.deepEqual(resolveOmni(entries, [], new Set(), allow), ['work', 'zeta_comm']);
    assert.deepEqual(resolveOmni(entries, ['work'], new Set(['zeta_comm']), allow), []);
  });
  it('[task-407] parses compose/multiline slash aliases cleanly while keeping leading-space and non-multiline literal', async () => {
    const omniMod = await import('../omnibox.ts');
    const shellMod = await import('../shell.ts');
    const spec = {
      slash: 'btw',
      title: '/btw',
      commandId: 'chatplug.message.btw',
      description: 'Ask a read-only side question',
      compose: true,
      multiline: true,
      emptyHint: 'Enter a question after /btw.',
    };
    const aliases = shellMod.buildWorkbenchSlashAliases(TEST_PAGES, new Map(), [{ plugin: 'chatplug', spec }], []);
    const found = aliases.find((a) => a.slash === 'btw');
    assert.equal(found?.compose, true);
    assert.equal(found?.multiline, true);
    assert.equal(found?.emptyHint, 'Enter a question after /btw.');
    const lookup = (n: string) => aliases.find((a) => a.slash === n);

    assert.equal(omniMod.parseSlashCommand('/btw q\nline 2'), null);
    assert.deepEqual(omniMod.parseSlashCommand('/btw q\nline 2', true), { raw: '/btw', name: 'btw', arg: 'q\nline 2' });
    assert.deepEqual(omniMod.matchSlashCommand('/btw q\nline 2', lookup), { raw: '/btw', name: 'btw', arg: 'q\nline 2' });
    assert.deepEqual(omniMod.matchSlashCommand('/btw   ', lookup), { raw: '/btw', name: 'btw', arg: '' });
    assert.deepEqual(omniMod.matchSlashCommand('/btw\n  ', lookup), { raw: '/btw', name: 'btw', arg: '' });
    assert.equal(omniMod.matchSlashCommand(' /btw literal', lookup), null);
    assert.equal(omniMod.matchSlashCommand('/\nbtw', lookup), null);
    assert.equal(omniMod.matchSlashCommand('/find a\nb', lookup), null);
    assert.equal(omniMod.matchSlashCommand('//comment\nline 2', lookup), null);
  });

  it('[task-505] surfaces actionable retryable error card instead of false unregistered empty state when a plugin module fails to load', () => {
    const src = readFileSync(new URL('../shell.ts', import.meta.url), 'utf8');
    assert.match(src, /const mountPageSlotFallback =/, 'shared slot fallback helper must exist');
    assert.match(src, /const retryPluginByName = async/, 'in-place plugin retry path must exist');
    assert.match(src, /data-action|dataset\['action'\] = 'retry-plugin'/, 'retry button must carry retry-plugin action');
    assert.match(src, /withQueryParam\(rawUrl, origin, '_imp_r'/, 'retry must cache-bust failed ESM import URL');
    assert.match(src, /if \(activePluginDisposers\.get\(entry\.name\) === pac\) activePluginDisposers\.delete\(entry\.name\);\s*pac\.abort\(\);/, 'registration errors must fail closed and abort partial disposers');
  });
  it('[task-636] dismisses mobile composer on cold headless-stage thread/channel nav, non-thread split details, and closeThread fallback while preserving desktop restore and draft flush', () => {
    const dismissFn = (shellMod as Record<string, unknown>)['shouldDismissMobileComposerOnNav'] as
      | ((input: {
          readonly prev: import('../shell.ts').WorkbenchParams;
          readonly next: import('../shell.ts').WorkbenchParams;
          readonly page: import('../pages.ts').WorkbenchPageDescriptor | undefined;
          readonly headlessActive?: boolean;
          readonly composer?: { readonly targetPageId: string; readonly scopeParam?: string; readonly detailParam?: string } | null;
          readonly detailParam?: string;
        }) => boolean)
      | undefined;
    assert.equal(typeof dismissFn, 'function', 'shouldDismissMobileComposerOnNav must be exported from shell.ts');

    const settingsPg = wb.SETTINGS_PAGE_DESCRIPTOR;
    const chatPg = TEST_PAGES.byId.get('chat')!;
    const tasksPg = TEST_PAGES.byId.get('tasks')!;
    const quotaPg = TEST_PAGES.byId.get('quota')!;

    // Cold headless stage (view === 'settings' before view adoption): open/close thread & channel switch must dismiss.
    assert.equal(
      dismissFn({
        prev: { view: 'settings', thread: '' },
        next: { view: 'settings', thread: 'msg-row-28' },
        page: settingsPg,
        headlessActive: true,
      }),
      true,
      'cold headless openThread must dismiss mobile composer',
    );
    assert.equal(
      dismissFn({
        prev: { view: 'settings', thread: 'msg-row-28' },
        next: { view: 'settings', thread: '' },
        page: settingsPg,
        headlessActive: true,
      }),
      true,
      'cold headless closeThread / goBack must dismiss mobile composer',
    );
    assert.equal(
      dismissFn({
        prev: { view: 'settings', channel: '' },
        next: { view: 'settings', channel: 'short' },
        page: settingsPg,
        headlessActive: true,
      }),
      true,
      'cold headless channel switch must dismiss mobile composer',
    );

    // Adopted headless stage (unregistered view slug, page === undefined).
    assert.equal(
      dismissFn({
        prev: { view: 'chat', thread: 'msg-row-28' },
        next: { view: 'chat', thread: '' },
        page: undefined,
        headlessActive: true,
      }),
      true,
    );
    assert.equal(
      dismissFn({
        prev: { view: 'chat', thread: '' },
        next: { view: 'chat', thread: '', q: 'filter' },
        page: undefined,
        headlessActive: true,
      }),
      false,
      'filter-only update on headless stage must not blur composer',
    );

    // Registered split pages (thread and non-thread details, scope, tab, view switch) vs filter-only edits.
    assert.equal(
      dismissFn({ prev: { view: 'chat', thread: 'msg-1' }, next: { view: 'chat', thread: '' }, page: chatPg }),
      true,
    );
    assert.equal(
      dismissFn({ prev: { view: 'tasks', task: 'task-1' }, next: { view: 'tasks', task: '' }, page: tasksPg }),
      true,
      'non-thread split detail close (tasks) must dismiss mobile composer',
    );
    assert.equal(
      dismissFn({ prev: { view: 'quota', focus: 'slot:a' }, next: { view: 'quota', focus: '' }, page: quotaPg }),
      true,
      'non-thread split detail close (quota) must dismiss mobile composer',
    );
    assert.equal(
      dismissFn({ prev: { view: 'agents' }, next: { view: 'chat' }, page: chatPg }),
      true,
      'view change must dismiss mobile composer',
    );
    assert.equal(
      dismissFn({ prev: { view: 'chat', q: '' }, next: { view: 'chat', q: 'hello' }, page: chatPg }),
      false,
      'filter-only change on registered page must not blur composer',
    );

    // closeThread fallback branch clearing a stale detailParam on a non-composer page (e.g. settings).
    assert.equal(
      dismissFn({
        prev: { view: 'settings', thread: 'msg-row-28' },
        next: { view: 'settings', thread: '' },
        page: settingsPg,
        headlessActive: false,
        detailParam: 'thread',
      }),
      true,
      'closeThread fallback branch must dismiss mobile composer when clearing detailParam',
    );
    assert.equal(
      dismissFn({
        prev: { view: 'settings', section: 'ui' },
        next: { view: 'settings', section: '' },
        page: settingsPg,
        headlessActive: false,
      }),
      true,
      'settings section unwind must dismiss mobile composer',
    );
    assert.equal(
      dismissFn({
        prev: { view: 'settings', q: '' },
        next: { view: 'settings', q: 'theme' },
        page: settingsPg,
        headlessActive: false,
      }),
      false,
    );
    // Active composer contribution on a non-split page still dismisses on scope/detail changes.
    assert.equal(
      dismissFn({
        prev: { view: 'settings', channel: '' },
        next: { view: 'settings', channel: 'ops' },
        page: settingsPg,
        headlessActive: false,
        composer: { targetPageId: 'settings', scopeParam: 'channel', detailParam: 'thread' },
      }),
      true,
      'active composer scope change must dismiss mobile composer',
    );

    // Verify shell.ts wires closeDetailOnTarget, closeThread fallback, restoreNavFocus, and flushActiveDraft cleanly.
    const src = readFileSync(new URL('../shell.ts', import.meta.url), 'utf8');
    assert.match(src, /dismissMobileComposerOnPageNav\(cur,\s*nextParams,\s*detailParam\)/);
    assert.match(src, /dismissMobileComposerOnPageNav\(cur,\s*nextParams,\s*target\.detailParam\)/);
    assert.match(src, /dismissMobileComposerOnPageNav\(cur,\s*next,\s*'thread'\)/);
    assert.match(src, /if \(shouldSuppressAutoFocus\(win\) && isComposerFocus\(target\)\) return false;/);
    assert.match(src, /ae\.closest\('imp-omnibox, imp-composer'\)/);
    assert.match(src, /const closeDetailOnTarget =[\s\S]{0,400}omniboxRef\?\.flushActiveDraft\(\)/);
    assert.match(src, /const openDetailOnTarget =[\s\S]{0,400}omniboxRef\?\.flushActiveDraft\(\)/);
    assert.match(src, /if \(stageView === HEADLESS_STAGE_VIEW\)[\s\S]{0,400}omniboxRef\?\.flushActiveDraft\(\)/);
  });

  it('shows accurate queued toast wording for offline Workbench nav pin/unpin and provisional promote', async () => {
    const { signal } = await import('@imp/core/reactive');
    type ToastOptions = import('@imp/components/toast').ToastOptions;
    type WorkingToastScope = import('@imp/components/toast').WorkingToastScope;
    type ImpToast = import('@imp/components/toast').ImpToast;
    type OutboxEntry = import('@imp/core/state').OutboxEntry;

    interface FakeToast {
      title: string;
      tone: string;
      durationMs: number;
      undo: unknown;
      dismissed: boolean;
      isConnected: boolean;
      morphs: ToastOptions[];
    }
    const mkToasts = (): { scope: WorkingToastScope; opened: FakeToast[]; emitted: ToastOptions[]; dismissed: FakeToast[] } => {
      const opened: FakeToast[] = [];
      const emitted: ToastOptions[] = [];
      const dismissed: FakeToast[] = [];
      const makeEl = (o: ToastOptions): FakeToast => ({
        title: o.title ?? o.message ?? '',
        tone: o.tone ?? 'neutral',
        durationMs: o.durationMs ?? 0,
        undo: o.undo,
        dismissed: false,
        isConnected: true,
        morphs: [o],
      });
      const scope: WorkingToastScope = {
        emit(o) {
          emitted.push(o);
          const el = makeEl(o);
          opened.push(el);
          return el as unknown as ImpToast;
        },
        open(title) {
          const el = makeEl({ title, tone: 'info', durationMs: 0 });
          opened.push(el);
          return el as unknown as ImpToast;
        },
        settle(el, o) {
          if (!el) { emitted.push(o); opened.push(makeEl(o)); return; }
          const m = el as unknown as FakeToast;
          if (m.dismissed || !m.isConnected) {
            if (o.tone === 'danger' || o.tone === 'warn') { emitted.push(o); opened.push(makeEl(o)); }
            return;
          }
          m.title = o.title ?? o.message ?? '';
          m.tone = o.tone ?? 'neutral';
          m.durationMs = o.durationMs ?? 6000;
          m.undo = o.undo;
          m.morphs.push(o);
        },
        dismiss(el) {
          if (!el) return;
          const m = el as unknown as FakeToast;
          if (!m.dismissed) { m.dismissed = true; m.isConnected = false; dismissed.push(m); }
        },
        clear() { for (const m of opened) scope.dismiss(m as unknown as ImpToast); },
      };
      return { scope, opened, emitted, dismissed };
    };
    const mkOp = (id: string, status: OutboxEntry['status'], label: string, pageNav: string, attempts = 0, dependsOn: readonly string[] = []): OutboxEntry => ({
      clientOpId: id, storeId: 'default', door: 'two-way', dependsOn, preconditions: [], ops: [], baseSnapshot: {},
      status, attempts, createdAt: 1, label,
      action: { kind: 'views.op', payload: { op: 'inst.move', targetId: 'vi_1', body: { page_nav: pageNav } } },
    });

    const createFlight = (shellMod as unknown as Record<string, unknown>)['createNavPinFlightToast'] as
      (opts: Record<string, unknown>) => {
        refreshBaseline(): void;
        settle(results: readonly unknown[]): void;
        fail(err: unknown): void;
        dismiss(): void;
      };
    assert.equal(typeof createFlight, 'function', 'createNavPinFlightToast must be exported');

    // 1. Offline handler returning 'queued' (pin & unpin) + Undo wired + silent suppression.
    for (const pinned of [true, false]) {
      const t = mkToasts();
      const undoPushes: string[] = [];
      let undoCalls = 0;
      const ac = new AbortController();
      const flight = createFlight({
        toasts: t.scope, title: 'Nav Ops', pinned, silent: false, provisional: false, signal: ac.signal,
        isCurrent: () => true, isOffline: () => true, getOutbox: () => [], getStoreId: () => 'default',
        undo: () => { undoCalls += 1; }, redo: () => {},
        pushUndo: (lbl: string) => { undoPushes.push(lbl); },
      });
      assert.equal(t.opened.length, 1);
      assert.equal(t.opened[0]!.title, `${pinned ? 'Pinning' : 'Unpinning'} Nav Ops\u2026`);
      flight.settle(['queued']);
      const expected = pinned ? 'Queued pin for Nav Ops' : 'Queued unpin for Nav Ops';
      assert.equal(t.opened[0]!.title, expected);
      assert.equal(t.opened[0]!.tone, 'neutral');
      assert.equal(typeof t.opened[0]!.undo, 'function', 'queued toast preserves Undo');
      (t.opened[0]!.undo as () => void)();
      assert.equal(undoCalls, 1);
      assert.deepEqual(undoPushes, [expected]);
    }
    // Offline syncNav returning boolean true after enqueueing / coalescing into state.outbox also settles queued.
    {
      const t = mkToasts();
      const ob = signal<readonly OutboxEntry[]>([]);
      const ac = new AbortController();
      const flight = createFlight({
        toasts: t.scope, title: 'Nav Ops', pinned: true, silent: false, provisional: false, signal: ac.signal,
        isCurrent: () => true, isOffline: () => true, getOutbox: (tr?: boolean) => (tr ? ob.value : ob.peek()),
        getStoreId: () => 'default', undo: () => {}, redo: () => {}, pushUndo: () => {},
      });
      ob.value = [mkOp('op-1', 'queued', 'Pin v_nav-ops', 'primary')];
      flight.settle([true]);
      assert.equal(t.opened[0]!.title, 'Queued pin for Nav Ops');
      assert.equal(t.opened[0]!.tone, 'neutral');

      // Coalesced Undo unpin mutating the same clientOpId offline also settles queued.
      const t2 = mkToasts();
      const ac2 = new AbortController();
      const flight2 = createFlight({
        toasts: t2.scope, title: 'Nav Ops', pinned: false, silent: false, provisional: false, signal: ac2.signal,
        isCurrent: () => true, isOffline: () => true, getOutbox: (tr?: boolean) => (tr ? ob.value : ob.peek()),
        getStoreId: () => 'default', undo: () => {}, redo: () => {}, pushUndo: () => {},
      });
      ob.value = [mkOp('op-1', 'queued', 'Unpin v_nav-ops', 'none')];
      flight2.settle([true]);
      assert.equal(t2.opened[0]!.title, 'Queued unpin for Nav Ops');
      assert.equal(t2.opened[0]!.tone, 'neutral');

      // Silent mode emits zero toasts and zero undo pushes.
      const t3 = mkToasts();
      const pushes: string[] = [];
      const flight3 = createFlight({
        toasts: t3.scope, title: 'Nav Ops', pinned: true, silent: true, provisional: false, signal: new AbortController().signal,
        isCurrent: () => true, isOffline: () => true, getOutbox: () => ob.peek(),
        getStoreId: () => 'default', undo: () => {}, redo: () => {}, pushUndo: (l: string) => pushes.push(l),
      });
      flight3.settle(['queued']);
      assert.equal(t3.opened.length, 0);
      assert.equal(pushes.length, 0);
    }

    // 2. Offline provisional promote (start offline + mid-flight offline) -> reconnect commit vs 403/409/unknown/cancel.
    {
      // 2a. Start offline -> immediately surfaces queued wording (finite duration, not indefinite Pinning...),
      //     then reconnect commit after queued toast auto-dismissed emits Pinned (ok + Undo).
      const t = mkToasts();
      const off = signal(true);
      const ob = signal<readonly OutboxEntry[]>([]);
      const pushes: string[] = [];
      const flight = createFlight({
        toasts: t.scope, title: 'Drag Fresh', pinned: true, silent: false, provisional: true, signal: new AbortController().signal,
        isCurrent: () => true, isOffline: (tr?: boolean) => (tr ? off.value : off.peek()),
        getOutbox: (tr?: boolean) => (tr ? ob.value : ob.peek()), getStoreId: () => 'default',
        undo: () => {}, redo: () => {}, pushUndo: (l: string) => pushes.push(l),
      });
      assert.equal(t.opened.length, 1);
      assert.equal(t.opened[0]!.title, 'Queued pin for Drag Fresh');
      assert.equal(t.opened[0]!.tone, 'neutral');
      assert.ok(t.opened[0]!.durationMs > 0, 'queued provisional toast must not hang with durationMs=0');
      // Simulate auto-dismiss while offline, an unrelated parked op, then reconnect commit.
      t.opened[0]!.dismissed = true;
      t.opened[0]!.isConnected = false;
      ob.value = [mkOp('op-unrelated', 'queued', 'Unrelated op', 'primary', 1)];
      off.value = false;
      flight.settle([undefined]);
      assert.equal(t.opened.length, 2, 'emits fresh Pinned toast when prior queued toast already dismissed');
      assert.equal(t.opened[1]!.title, 'Pinned Drag Fresh to nav');
      assert.equal(t.opened[1]!.tone, 'ok');
      assert.equal(typeof t.opened[1]!.undo, 'function');
      assert.deepEqual(pushes, ['Pinned Drag Fresh to nav']);

      // 2b. Start online -> go offline mid-flight -> morphs Pinning... into Queued pin, then reconnect commit morphs in-place to Pinned.
      const t2 = mkToasts();
      const off2 = signal(false);
      const ob2 = signal<readonly OutboxEntry[]>([]);
      const flight2 = createFlight({
        toasts: t2.scope, title: 'Drag Fresh', pinned: true, silent: false, provisional: true, signal: new AbortController().signal,
        isCurrent: () => true, isOffline: (tr?: boolean) => (tr ? off2.value : off2.peek()),
        getOutbox: (tr?: boolean) => (tr ? ob2.value : ob2.peek()), getStoreId: () => 'default',
        undo: () => {}, redo: () => {}, pushUndo: () => {},
      });
      assert.equal(t2.opened[0]!.title, 'Pinning Drag Fresh\u2026');
      assert.equal(t2.opened[0]!.durationMs, 0);
      off2.value = true;
      assert.equal(t2.opened[0]!.title, 'Queued pin for Drag Fresh');
      assert.equal(t2.opened[0]!.tone, 'neutral');
      assert.ok(t2.opened[0]!.durationMs > 0);
      off2.value = false;
      flight2.settle([undefined]);
      assert.equal(t2.opened.length, 1, 'morphs still-visible queued toast in place on reconnect commit');
      assert.equal(t2.opened[0]!.title, 'Pinned Drag Fresh to nav');
      assert.equal(t2.opened[0]!.tone, 'ok');
      assert.equal(typeof t2.opened[0]!.undo, 'function');

      // 2c. Offline provisional promote -> 403 danger, 409 / E_OP_UNKNOWN warn, and cancel danger.
      for (const [err, expectedTone] of [
        [Object.assign(new Error('permission denied'), { status: 403 }), 'danger'],
        [Object.assign(new Error('Conflict'), { code: 'E_CAS_CONFLICT' }), 'warn'],
        [Object.assign(new Error('Needs review'), { code: 'E_OP_UNKNOWN' }), 'warn'],
        [Object.assign(new Error('Cancelled'), { code: 'E_CANCELLED' }), 'danger'],
      ] as const) {
        const te = mkToasts();
        const fe = createFlight({
          toasts: te.scope, title: 'Drag Fresh', pinned: true, silent: false, provisional: true, signal: new AbortController().signal,
          isCurrent: () => true, isOffline: () => true, getOutbox: () => [], getStoreId: () => 'default',
          undo: () => {}, redo: () => {}, pushUndo: () => {},
        });
        te.opened[0]!.dismissed = true;
        te.opened[0]!.isConnected = false;
        fe.fail(err);
        assert.equal(te.opened.at(-1)!.tone, expectedTone);
        assert.equal(te.opened.at(-1)!.title, err.message);
      }
    }

    // 3. Online commit, mixed handlers & stale epoch / abort dismissal.
    {
      // Online commit (void / true, no queued op) keeps exact Pinned/Unpinned tone: 'ok',
      // even if a pre-existing unrelated queued op bumps retry attempts while in flight.
      const tOk = mkToasts();
      const obOk = signal<readonly OutboxEntry[]>([mkOp('op-unrelated', 'queued', 'Earlier', 'primary', 0)]);
      const fOk = createFlight({
        toasts: tOk.scope, title: 'Nav Ops', pinned: true, silent: false, provisional: false, signal: new AbortController().signal,
        isCurrent: () => true, isOffline: () => false, getOutbox: (tr?: boolean) => (tr ? obOk.value : obOk.peek()),
        getStoreId: () => 'default', undo: () => {}, redo: () => {}, pushUndo: () => {},
      });
      obOk.value = [mkOp('op-unrelated', 'queued', 'Earlier', 'primary', 1)];
      fOk.settle([undefined, true]);
      assert.equal(tOk.opened[0]!.title, 'Pinned Nav Ops to nav');
      assert.equal(tOk.opened[0]!.tone, 'ok');

      // Mixed handlers where one resolves 'queued' settles with queued wording.
      const tMix = mkToasts();
      const fMix = createFlight({
        toasts: tMix.scope, title: 'Nav Ops', pinned: false, silent: false, provisional: false, signal: new AbortController().signal,
        isCurrent: () => true, isOffline: () => false, getOutbox: () => [], getStoreId: () => 'default',
        undo: () => {}, redo: () => {}, pushUndo: () => {},
      });
      fMix.settle([undefined, 'queued']);
      assert.equal(tMix.opened[0]!.title, 'Queued unpin for Nav Ops');
      assert.equal(tMix.opened[0]!.tone, 'neutral');

      // Online parked op (behind a failed/retrying op in outbox) also settles queued.
      const tPark = mkToasts();
      const obPark = signal<readonly OutboxEntry[]>([mkOp('op-head', 'queued', 'Earlier', 'primary', 1)]);
      const fPark = createFlight({
        toasts: tPark.scope, title: 'Nav Ops', pinned: true, silent: false, provisional: false, signal: new AbortController().signal,
        isCurrent: () => true, isOffline: () => false, getOutbox: (tr?: boolean) => (tr ? obPark.value : obPark.peek()),
        getStoreId: () => 'default', undo: () => {}, redo: () => {}, pushUndo: () => {},
      });
      obPark.value = [...obPark.peek(), mkOp('op-dep', 'queued', 'Pin v_nav-ops', 'primary', 0, ['op-head'])];
      fPark.settle([true]);
      assert.equal(tPark.opened[0]!.title, 'Queued pin for Nav Ops');
      assert.equal(tPark.opened[0]!.tone, 'neutral');

      // Stale epoch (!isCurrent()) and abort immediately dismiss without flashing a stale toast.
      const tStale = mkToasts();
      let current = true;
      const fStale = createFlight({
        toasts: tStale.scope, title: 'Nav Ops', pinned: true, silent: false, provisional: false, signal: new AbortController().signal,
        isCurrent: () => current, isOffline: () => false, getOutbox: () => [], getStoreId: () => 'default',
        undo: () => {}, redo: () => {}, pushUndo: () => {},
      });
      current = false;
      fStale.settle([true]);
      assert.equal(tStale.dismissed.length, 1);
      assert.equal(tStale.opened[0]!.title, 'Pinning Nav Ops\u2026', 'no stale Pinned flash');

      const tAbort = mkToasts();
      const abortAc = new AbortController();
      const fAbort = createFlight({
        toasts: tAbort.scope, title: 'Drag Fresh', pinned: true, silent: false, provisional: true, signal: abortAc.signal,
        isCurrent: () => !abortAc.signal.aborted, isOffline: () => true, getOutbox: () => [], getStoreId: () => 'default',
        undo: () => {}, redo: () => {}, pushUndo: () => {},
      });
      abortAc.abort();
      assert.equal(tAbort.dismissed.length, 1, 'abort immediately dismisses pending queued toast');
      fAbort.settle([undefined]);
      assert.equal(tAbort.opened.length, 1, 'post-abort settle never emits a stale toast');
    }
  });

  it('guards plugin.status attachment refreshes and coalesces settings boot-seed values onto legacy boot', async () => {
    const src = readFileSync(new URL('../shell.ts', import.meta.url), 'utf8');

    // 1. Both live sync-op and legacy SSE plugin-event branches must gate refreshAttachmentSources()
    //    on `!isStatusPulse` (matching invalidateProvidersCache) while keeping non-status plugin
    //    lifecycle events (`table.put`/`table.patch`/`table.deleted` on `plugins`, `plugin.group_toggled`,
    //    `plugin.*` / `plugins.*`) refreshing attachment sources.
    const liveBranch = src.match(/const isStatusPulse = op\.kind === 'emit_event' && op\.eventKind === 'plugin\.status';[\s\S]{0,260}/);
    assert.ok(liveBranch, 'expected live sync-op plugin event branch in shell.ts');
    assert.match(
      liveBranch[0],
      /if\s*\(\s*!isStatusPulse\s*\)\s*void\s+refreshAttachmentSources\(\);/,
      `live plugin.status pulse must not invoke refreshAttachmentSources(): ${liveBranch[0]}`,
    );
    const sseBranch = src.match(/evt\.kind === 'plugin_status'[\s\S]{0,600}/);
    assert.ok(sseBranch, 'expected legacy SSE plugin event branch in shell.ts');
    assert.match(
      sseBranch[0],
      /const\s+notStatusPulse\s*=\s*evt\.kind !== 'plugin_status' && evt\.kind !== 'plugin\.status';[\s\S]{0,120}if\s*\(\s*notStatusPulse\s*\)\s*void\s+refreshAttachmentSources\(\);/,
      `SSE plugin_status/plugin.status pulse must not invoke refreshAttachmentSources(): ${sseBranch[0]}`,
    );

    // 2. Settings boot-seed coalescing in shell.ts:
    //    - runLegacyBoot MUST preserve the Direct-Store probe gate (`if (directStoreReady && (await directStoreReady)) return;`)
    //      before readCache.fetchBoot(...) so static-shell Direct-Store boots emit 0 legacy /api/boot GETs.
    //    - fetchFullSettings(!forceFreshValues) MUST await the active boot gate before getVals() so
    //      ReadCache.fetchBoot registers b.bf (and seeds active_seed.settings) before /api/settings?view=values fires,
    //      without blocking when forceFreshValues === true.
    const legacyBootBlock = src.match(/const runLegacyBoot = async \(\): Promise<void> => \{[\s\S]{0,520}\};/);
    assert.ok(legacyBootBlock, 'expected runLegacyBoot block in shell.ts');
    assert.match(
      legacyBootBlock[0],
      /if\s*\(\s*directStoreReady\s*&&\s*\(await directStoreReady\)\s*\)\s*return;/,
      'runLegacyBoot must keep Direct-Store probe gate before readCache.fetchBoot',
    );
    const fullSettingsBlock = src.match(/const fetchFullSettings = async \(forceFreshValues: boolean\): Promise<SettingsSnapshot> => \{[\s\S]{0,1200}/);
    assert.ok(fullSettingsBlock, 'expected fetchFullSettings block in shell.ts');
    const valsBlock = fullSettingsBlock[0].match(/if\s*\(\s*!forceFreshValues\s*\)\s*\{[\s\S]{0,400}\}/);
    assert.ok(valsBlock, 'expected !forceFreshValues guard in fetchFullSettings');
    assert.match(
      valsBlock[0],
      /await\s+legacyBootP\.catch\(\(\)\s*=>\s*null\)/,
      `fetchFullSettings(!forceFreshValues) must await legacyBootP before getVals(): ${valsBlock[0]}`,
    );

    // 3. Behavioral ReadCache coalescing + Direct-Store probe simulation matching shell.ts order:
    //    (a) Static-shell legacy server (directStore probe resolves null): awaiting legacyBootP lets
    //        fetchBoot seed /api/settings?view=values so only 1 /api/boot GET + 0 /api/settings?view=values GETs fire.
    //    (b) Direct-Store static-shell (directStore probe resolves binding): 0 /api/boot GETs fire and
    //        settings hydration completes without hanging.
    //    (c) Failed/aborted boot or forceFreshValues=true: never hangs and falls back to /api/settings?view=values.
    const { createReadCache, wrapImpClientWithReadCache } = await import('../offline_cache.ts');
    const { createImpClient } = await import('@imp/core/host/client');
    const settingsValuesBody = {
      view: 'values',
      schemaHash: 'sh-916',
      file: { path: '/tmp/config.toml', exists: true, writable: true, baseHash: 'bh-916', overrideCount: 0 },
      values: { ui: { theme: 'terminal-one-dark' } },
      meta: {},
      pendingRestartKeys: [],
      allowRestart: false,
      unmodeledSections: [],
    };
    const mkResp = (body: unknown, etag?: string): Response =>
      new Response(JSON.stringify(body), {
        status: 200,
        headers: { 'content-type': 'application/json', ...(etag ? { etag } : {}) },
      });

    // (a) Legacy static-shell boot: probe returns null, fetchBoot seeds active_seed.settings.
    {
      const seen: string[] = [];
      const raw = createImpClient({
        fetch: async (input) => {
          const url = String(input);
          seen.push(url);
          if (url.startsWith('/api/boot?')) {
            return mkResp({
              as_of_seq: 12,
              store_uid: 'uid-916',
              schema_version: 2,
              rev_epoch: 'ep-1',
              domain_revs: { settings: 3, plugins: 1 },
              viewer_revs: { settings: 0, plugins: 0 },
              chrome_summary: null,
              active_seed: { view: 'settings', settings: settingsValuesBody },
            }, 'W/"boot:uid-916:v1:12:0"');
          }
          if (url === '/api/settings?view=values') return mkResp(settingsValuesBody);
          return mkResp({ ok: true });
        },
      });
      const rc = createReadCache({ client: raw, defaultStoreId: 'default' });
      const wrapped = wrapImpClientWithReadCache(raw, rc);
      const directProbe = new Promise<null>((r) => setTimeout(() => r(null), 10));
      let legacyBootP: Promise<void> | null = (async () => {
        if (await directProbe) return;
        await rc.fetchBoot({ storeId: 'default', view: 'settings', channel: 'main' });
      })().finally(() => { legacyBootP = null; });
      await legacyBootP.catch(() => null);
      const res = await wrapped.fetch('/api/settings?view=values');
      assert.equal(res.status, 200);
      assert.equal(res.headers.get('x-imp-read-cache'), 'l1');
      assert.deepEqual(seen.filter((u) => u.startsWith('/api/settings')), [], 'boot-seeded /api/settings?view=values must not hit network');
      assert.equal(seen.filter((u) => u.startsWith('/api/boot?')).length, 1);
      assert.equal(rc.stats('default').bootSeeds, 1);
      rc.dispose();
    }

    // (b) Direct-Store static-shell boot: probe resolves binding -> 0 /api/boot GETs and legacyBootP resolves promptly.
    {
      const seen: string[] = [];
      const raw = createImpClient({
        fetch: async (input) => { seen.push(String(input)); return mkResp({ ok: true }); },
      });
      const rc = createReadCache({ client: raw, defaultStoreId: 'default' });
      const directProbe = Promise.resolve({ activeStoreId: 'main' });
      const legacyBootP: Promise<void> = (async () => {
        if (await directProbe) return;
        await rc.fetchBoot({ storeId: 'default', view: 'settings', channel: 'main' });
      })();
      await legacyBootP.catch(() => null);
      assert.equal(seen.filter((u) => u.startsWith('/api/boot')).length, 0, 'Direct-Store boot must emit 0 /api/boot GETs');
      rc.dispose();
    }

    // (c) Failed/aborted boot falls back cleanly to /api/settings?view=values without hanging.
    {
      const seen: string[] = [];
      const raw = createImpClient({
        fetch: async (input) => {
          const url = String(input);
          seen.push(url);
          if (url.startsWith('/api/boot?')) throw new Error('offline');
          return mkResp(settingsValuesBody);
        },
      });
      const rc = createReadCache({ client: raw, defaultStoreId: 'default' });
      const wrapped = wrapImpClientWithReadCache(raw, rc);
      const legacyBootP = rc.fetchBoot({ storeId: 'default', view: 'settings', channel: 'main' }).then(() => undefined);
      await legacyBootP.catch(() => null);
      const res = await wrapped.fetch('/api/settings?view=values');
      assert.equal(res.status, 200);
      assert.equal(seen.filter((u) => u === '/api/settings?view=values').length, 1);
      rc.dispose();
    }
  });

  it('pushes history on Settings sub-section navigation and routes workbench.navigate({ view: "servers" }) to host switcher', () => {
    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    assert.match(
      shellSrc,
      /setSection:\s*\(section\)\s*=>\s*\{\s*if\s*\(params\.peek\(\)\.view\s*===\s*'settings'\)\s*setParams\(\{\s*section\s*\},\s*\{\s*history:\s*section\s*\?\s*'push'\s*:\s*'replace'\s*\}\);\s*\}/,
      'Settings setSection must push history for non-empty sub-sections and replace only when clearing',
    );
    const navIdx = shellSrc.indexOf("'workbench.navigate'");
    assert.ok(navIdx >= 0, 'workbench.navigate command must exist');
    const navSlice = shellSrc.slice(navIdx, navIdx + 600);
    assert.match(
      navSlice,
      /if\s*\(isHostServersView\(rawView\)\)\s*\{\s*openServers\(\);\s*return;\s*\}/,
      'workbench.navigate must dispatch the host Servers view to openServers()',
    );
    assert.match(
      shellSrc,
      /const openServers = \(\): void => \{\s*if\s*\(!embedSwitcher\)\s*\{\s*platformAdapter\.openInstanceSwitcher\(\);\s*return;\s*\}/,
      'hosts without switcher.embed_v1 must keep the full-screen platformAdapter.openInstanceSwitcher()',
    );
  });
});
