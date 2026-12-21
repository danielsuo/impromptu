// W2 (task-6135) Node unit & structural verification for plugins/workbench/ui (`todo/WORKBENCH.md` §§1-3.4, §6.2 #1-#4, #6d/e).
// Covers: URL/deep-link parser & serializer, deterministic Omni/Thread target & per-target draft store + LRU + persistence,
// code-fence & inline-code @mention exclusion, offline FIFO message outbox with clientOpId deduplication, strict 2-shortcut
// default keymap (Linux/Win Ctrl + macOS Cmd) + live [ui.shortcuts].bindings override/unbind/reset, topbar <=2 slot cap,
// settings search/modified filter + 6-layer provenance + shortcut extraction, secret scrubbing & sanitization, and static
// architectural hygiene (0 Shadow DOM, 0 innerHTML/eval/any/@ts-*, 0 cross-plugin imports, 0 raw CSS colors, 0 inline style attrs).

import assert from 'node:assert/strict';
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

const [
  keyMod,
  wb,
  shellMod,
] = await Promise.all([
  import('@imp/core/key'),
  import('../index.ts'),
  import('../shell.ts'),
]);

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

describe('plugins/workbench/ui — W2 unit & structural oracles', () => {
  it('1. parses & serializes normative WORKBENCH.md §1.2 deep-link URL params cleanly', () => {
    const def = wb.parseWorkbenchParams(new URLSearchParams('?layout=mvp'));
    assert.deepEqual(def, wb.DEFAULT_WORKBENCH_PARAMS);
    assert.equal(def.view, 'chat');
    assert.equal(def.thread, '');
    assert.equal(def.tab, '');

    // Bare ?view=quota leaves tab empty (never fabricating tab='models') so models.quota can
    // select its capability-driven default (e.g. Slots when shared-slot buckets exist), while
    // explicit tab=models / tab=all / tab=slots round-trip verbatim.
    const bareQuota = wb.parseWorkbenchParams(new URLSearchParams('?view=quota&channel=imp%3A%3Aflywheel'));
    assert.equal(bareQuota.view, 'quota');
    assert.equal(bareQuota.tab, '');
    assert.equal(bareQuota.channel, 'imp::flywheel');
    assert.equal(wb.serializeWorkbenchParams(new URLSearchParams(), bareQuota).toString(), 'view=quota&channel=imp%3A%3Aflywheel');
    for (const explicitTab of ['models', 'all', 'slots', 'guardrails']) {
      const parsed = wb.parseWorkbenchParams(new URLSearchParams(`?view=quota&tab=${explicitTab}`));
      assert.equal(parsed.tab, explicitTab);
      assert.equal(wb.serializeWorkbenchParams(new URLSearchParams(), parsed).get('tab'), explicitTab);
    }

    const rich = wb.parseWorkbenchParams(
      new URLSearchParams(
        '?layout=mvp&view=settings&thread=msg-42&section=ui.shortcuts&q=theme&modified=1&tab=slots&window=24h&status=busy&focus=agent-1',
      ),
    );
    assert.equal(rich.view, 'settings');
    assert.equal(rich.thread, 'msg-42');

    // ?view=guardrails maps cleanly to view='quota', tab='guardrails' (task-6185).
    const gr = wb.parseWorkbenchParams(new URLSearchParams('?layout=mvp&view=guardrails&focus=slot:shared-1'));
    assert.equal(gr.view, 'quota');
    assert.equal(gr.tab, 'guardrails');
    assert.equal(gr.focus, 'slot:shared-1');
    const grExplicit = wb.parseWorkbenchParams(new URLSearchParams('?view=quota&tab=guardrails&window=24h'));
    assert.equal(grExplicit.view, 'quota');
    assert.equal(grExplicit.tab, 'guardrails');
    assert.equal(grExplicit.window, '24h');
    assert.equal(rich.section, 'ui.shortcuts');
    assert.equal(rich.q, 'theme');
    assert.equal(rich.modified, '1');
    assert.equal(rich.tab, 'slots');
    assert.equal(rich.window, '24h');
    assert.equal(rich.status, 'busy');
    assert.equal(rich.focus, 'agent-1');
    assert.equal(rich.agent, '');

    // ?view=agents&agent=<name> deep-link round-trips cleanly and omits empty agent (task-6315).
    const ad = wb.parseWorkbenchParams(new URLSearchParams('?view=agents&agent=worker1&status=working'));
    assert.equal(ad.view, 'agents');
    assert.equal(ad.agent, 'worker1');
    assert.equal(ad.status, 'working');
    const adSer = wb.serializeWorkbenchParams(new URLSearchParams(), ad);
    assert.equal(adSer.get('view'), 'agents');
    assert.equal(adSer.get('agent'), 'worker1');
    assert.equal(adSer.get('status'), 'working');
    const adCleared = wb.serializeWorkbenchParams(adSer, { ...ad, agent: '' });
    assert.equal(adCleared.has('agent'), false);
    assert.equal(adCleared.get('status'), 'working');

    // Invalid view falls back to default (or configured default_view) without throwing.
    const bad = wb.parseWorkbenchParams(new URLSearchParams('?layout=mvp&view=channels'));
    assert.equal(bad.view, 'chat');
    assert.equal(wb.parseWorkbenchParams(new URLSearchParams('?layout=mvp'), 'quota').view, 'quota');
    assert.equal(wb.isWorkbenchViewId('chat'), true);
    assert.equal(wb.isWorkbenchViewId('quota'), true);
    assert.equal(wb.isWorkbenchViewId('agents'), true);
    assert.equal(wb.isWorkbenchViewId('settings'), true);
    assert.equal(wb.isWorkbenchViewId('channels'), false);

    // Serializer strips stale `layout=mvp`, preserves unrelated query params, and omits default parameters for clean `/` URLs.
    const serDefault = wb.serializeWorkbenchParams(new URLSearchParams('layout=mvp'), wb.DEFAULT_WORKBENCH_PARAMS);
    assert.equal(serDefault.toString(), '');
    const serClean = wb.serializeWorkbenchParams(new URLSearchParams(''), wb.DEFAULT_WORKBENCH_PARAMS);
    assert.equal(serClean.toString(), '');
    const serThread = wb.serializeWorkbenchParams(new URLSearchParams('layout=mvp&utm=keep'), {
      ...wb.DEFAULT_WORKBENCH_PARAMS,
      view: 'settings',
      thread: 'msg-42',
      q: 'port',
    });
    const round = wb.parseWorkbenchParams(serThread);
    assert.equal(round.view, 'settings');
    assert.equal(round.thread, 'msg-42');
    assert.equal(round.q, 'port');
    assert.equal(serThread.get('layout'), null, 'stale layout=mvp must be stripped');
    assert.equal(serThread.get('utm'), 'keep', 'unrelated query params must be preserved');
    // Non-mvp layout param (e.g. unknown) is neither required nor triggers a dual shell; canonical `/` holds no layout param.
    const serGuardrails = wb.serializeWorkbenchParams(new URLSearchParams('layout=mvp'), {
      ...wb.DEFAULT_WORKBENCH_PARAMS,
      view: 'quota',
      tab: 'guardrails',
      window: '5m',
    });
    assert.equal(serGuardrails.toString(), 'view=quota&tab=guardrails&window=5m');
  });

  it('2. resolves deterministic Omni/Thread target & per-target DraftStore with 64-entry FIFO cap and reload persistence (§6.2 #3)', () => {
    // Target depends ONLY on `param.thread` and explicit chip dismissal — never on `param.view`!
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
    assert.equal(wb.THREAD_PLACEHOLDER, 'Reply \u00b7 ? \u00b7 / \u00b7 @');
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

  it('4. replays offline FIFO MessageOutbox in strict order with stable clientOpId and 0 duplicates (§6.2 #3)', async () => {
    let saved: readonly import('../index.ts').OutboxRecord[] = [];
    const persistence: import('../index.ts').OutboxPersistence = {
      loadSync: () => [...saved],
      save: (records) => {
        saved = [...records];
      },
    };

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

    const outbox = wb.createMessageOutbox({ persistence, commit, retryMs: 10 });
    outbox.setOffline(true);
    void outbox.enqueue({
      clientOpId: 'op-1',
      target: { kind: 'omni' },
      body: 'first offline',
      mentions: [],
      attachments: [],
    });
    void outbox.enqueue({
      clientOpId: 'op-2',
      target: { kind: 'thread', threadId: 'msg-42', shortId: '42' },
      body: 'second offline',
      mentions: ['alice'],
      attachments: [],
    });
    assert.deepEqual(
      outbox.items.value.map((r) => r.clientOpId),
      ['op-1', 'op-2'],
    );

    // Explicit `setOffline(true)` must suppress retry timers and retain FIFO persistence.
    await new Promise((r) => setTimeout(r, 35));
    await outbox.flush();
    assert.equal(commitAttempts, 0);
    assert.equal(committed.length, 0);
    assert.equal(outbox.items.value.length, 2);
    assert.equal(saved.length, 2);
    outbox.dispose();

    // Reconnect (including simulated restart hydrating from persistence) drains in exact order with 0 duplicates.
    online = true;
    const restarted = wb.createMessageOutbox({ persistence, commit });
    assert.equal(restarted.items.value.length, 2);
    await Promise.all([restarted.flush(), restarted.flush()]);
    assert.deepEqual(committed, [
      { clientOpId: 'op-1', text: 'first offline', threadId: null },
      { clientOpId: 'op-2', text: 'second offline', threadId: 'msg-42' },
    ]);
    assert.equal(restarted.items.value.length, 0);
    assert.equal(saved.length, 0);
    restarted.dispose();
  });

  it('5. enforces strict 2-shortcut default keymap (Linux/Win + macOS) and live [ui.shortcuts].bindings override/unbind/reset (§6.2 #2)', () => {
    assert.deepEqual([...wb.BUILTIN_DEFAULT_CHORDS].sort(), ['Mod+Shift+f', 'Mod+Shift+p']);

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
      ): import('../index.ts').ResolvedWorkbenchKeymap => {
        bindAc.abort();
        bindAc = new AbortController();
        const resolved = wb.resolveWorkbenchKeymap(ov);
        engine.setPreset(resolved.preset);
        engine.setSingleKeyPrefixesEnabled(resolved.needsSingleKeyPrefix);
        engine.register(resolved.registrations, { signal: bindAc.signal });
        return resolved;
      };
      const baseKm = applyOverrides({ bindings: {} });
      assert.equal(baseKm.preset, 'minimal');
      assert.deepEqual(baseKm.builtinChords, ['Mod+Shift+f', 'Mod+Shift+p']);
      assert.deepEqual(baseKm.userChords, []);
      assert.equal(baseKm.needsSingleKeyPrefix, false);

      assert.deepEqual(engine.chordsFor('workbench.feedback.open'), ['Mod+Shift+f']);
      assert.deepEqual(engine.chordsFor('workbench.omnibox.focus'), ['Mod+Shift+p']);
      assert.deepEqual(engine.chordsFor('workbench.view.settings'), []);

      const mkKey = (
        key: string,
        mods: { ctrl?: boolean; meta?: boolean; shift?: boolean; alt?: boolean } = {},
      ): KeyboardEvent =>
        ({
          key,
          code: '',
          ctrlKey: Boolean(mods.ctrl),
          metaKey: Boolean(mods.meta),
          shiftKey: Boolean(mods.shift),
          altKey: Boolean(mods.alt),
          repeat: false,
          isComposing: false,
          defaultPrevented: false,
          target: null,
          preventDefault() {
            Object.defineProperty(this, 'defaultPrevented', { value: true, configurable: true });
          },
          stopPropagation() {},
        }) as unknown as KeyboardEvent;
      const mod = platform === 'mac' ? { meta: true } : { ctrl: true };

      // Every unmapped chord MUST fire 0 commands.
      for (const ev of [
        mkKey(',', mod),
        mkKey('k', mod),
        mkKey('[', mod),
        mkKey(']', mod),
        mkKey('A', { ...mod, shift: true }),
        mkKey('R', { ...mod, shift: true }),
        mkKey('?', { shift: true }),
        mkKey('/'),
        mkKey('g'),
        mkKey('c'),
        mkKey(' '),
      ]) {
        engine.handleKeyDown(ev);
      }
      assert.deepEqual(fired, [], `unmapped chords fired on ${platform}: ${fired.join(',')}`);

      // Both built-in chords fire cleanly (including uppercase shifted key on Linux/Win & lowercase on macOS).
      engine.handleKeyDown(mkKey(platform === 'mac' ? 'p' : 'P', { ...mod, shift: true }));
      engine.handleKeyDown(mkKey(platform === 'mac' ? 'f' : 'F', { ...mod, shift: true }));
      assert.deepEqual(fired, ['workbench.omnibox.focus', 'workbench.feedback.open']);
      fired.length = 0;

      // Live `[ui.shortcuts].bindings` user override activates `Mod+,` + multi-stroke `g c` and unbinds `Mod+Shift+f` via `""`.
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
              path: 'ui.shortcuts.bindings',
              key: 'bindings',
              control: 'record_map',
              source: 'user',
              modified: true,
              userValue: {
                'workbench.view.settings': 'Mod+,',
                'workbench.view.chat': 'g c',
                'workbench.feedback.open': '',
              },
              effectiveValue: {
                'workbench.view.settings': 'Mod+,',
                'workbench.view.chat': 'g c',
                'workbench.feedback.open': '',
              },
            }),
          ],
        },
      ]);
      const ov = wb.extractShortcutOverrides(snap);
      assert.equal(ov.preset, 'minimal');
      assert.equal(ov.bindings['workbench.view.settings'], 'Mod+,');
      assert.equal(ov.bindings['workbench.view.chat'], 'g c');
      assert.equal(ov.bindings['workbench.feedback.open'], '');
      const userKm = applyOverrides(ov);
      // Unbinding `Mod+Shift+f` leaves only `Mod+Shift+p` in `builtinChords` while user bindings live in `userChords`.
      assert.deepEqual(userKm.builtinChords, ['Mod+Shift+p']);
      assert.deepEqual(userKm.userChords, ['Mod+Comma', 'g c']);
      assert.equal(userKm.needsSingleKeyPrefix, true);

      // Rebinding `workbench.omnibox.focus` to a non-modifier chord enables single-key guard and stays on `user` layer.
      const reboundOmni = wb.resolveWorkbenchKeymap({ bindings: { 'workbench.omnibox.focus': '/' } });
      assert.deepEqual(reboundOmni.builtinChords, ['Mod+Shift+f']);
      assert.deepEqual(reboundOmni.userChords, ['Slash']);
      assert.equal(reboundOmni.needsSingleKeyPrefix, true);
      const slashReg = reboundOmni.registrations.find((r) => r.chord === 'Slash');
      assert.equal(slashReg?.when, '!focus.editable && !focus.capture');
      assert.equal(wb.resolveWorkbenchKeymap({ preset: 'standard', bindings: {} }).preset, 'standard');
      assert.equal(wb.resolveWorkbenchKeymap({ preset: 'vim', bindings: {} }).needsSingleKeyPrefix, true);

      engine.handleKeyDown(mkKey(',', mod));
      engine.handleKeyDown(mkKey('F', { ...mod, shift: true }));
      engine.handleKeyDown(mkKey('g'));
      engine.handleKeyDown(mkKey('c'));
      assert.deepEqual(fired, ['workbench.view.settings', 'workbench.view.chat']);

      // Reset removes user chords and restores built-in `Mod+Shift+f`.
      fired.length = 0;
      applyOverrides({ bindings: {} });
      engine.handleKeyDown(mkKey(',', mod));
      engine.handleKeyDown(mkKey('g'));
      engine.handleKeyDown(mkKey('c'));
      engine.handleKeyDown(mkKey('f', { ...mod, shift: true }));
      assert.deepEqual(fired, ['workbench.feedback.open']);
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
    assert.equal(wb.countModifiedFields(snap), 1);
    const modOnly = wb.filterSettingsSections(sections, '', true);
    assert.equal(modOnly.length, 1);
    assert.deepEqual(modOnly[0]?.fields.map((f) => f.path), ['ui.theme']);
    const byQuery = wb.filterSettingsSections(sections, 'ui.port', false);
    assert.deepEqual(byQuery[0]?.fields.map((f) => f.path), ['ui.port']);
    assert.deepEqual(wb.extractEnumOptions(sections[0]!.fields[0]!.schema), ['default', 'warm-paper', 'terminal', 'terminal-one-dark']);
    assert.equal(wb.formatThemeOptionLabel('terminal-one-dark'), 'Terminal One Dark (Atom)');
    assert.equal(wb.formatThemeOptionLabel('terminal'), 'Terminal (Phosphor)');
    assert.notEqual(wb.formatThemeOptionLabel('terminal-one-dark'), wb.formatThemeOptionLabel('terminal'));
    assert.equal(wb.formatThemeOptionLabel('custom-theme'), 'custom-theme');

    // Provenance badges cover user, cli, env, role, bundle_default, and default cleanly.
    assert.ok(wb.provenanceBadgeSpec(sections[0]!.fields[0]!) !== null);
    const cliBadge = wb.provenanceBadgeSpec(sections[0]!.fields[1]!);
    assert.ok(cliBadge !== null && /--ui-port|cli/i.test(cliBadge.label));
    const envBadge = wb.provenanceBadgeSpec(sections[0]!.fields[2]!);
    assert.ok(envBadge !== null && /IMP_UI_TOKEN|env/i.test(envBadge.label));

    // Per-key sparse `record_map` helpers (preserves sibling `[REDACTED]` secrets & comments).
    assert.equal(wb.formatSettingLeafPath('models.gemini.headers', 'X-Client'), 'models.gemini.headers.X-Client');
    assert.equal(
      wb.formatSettingLeafPath('ui.shortcuts.bindings', 'workbench.view.settings'),
      'ui.shortcuts.bindings."workbench.view.settings"',
    );
    assert.equal(
      wb.formatSettingLeafPath('models.entries', 'gemini:"fast"'),
      'models.entries."gemini:\\"fast\\""',
    );
    assert.equal(wb.containsRedactedPlaceholder({ Authorization: '[REDACTED]', Accept: 'application/json' }), true);
    assert.equal(wb.containsRedactedPlaceholder({ nested: [{ ok: 'value' }] }), false);
    assert.deepEqual(
      wb.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'string' } }, 'hello'),
      { ok: true, value: 'hello' },
    );
    assert.equal(
      wb.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'string' } }, '[REDACTED]').ok,
      false,
    );
    assert.deepEqual(
      wb.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'integer' } }, '42'),
      { ok: true, value: 42 },
    );
    assert.deepEqual(
      wb.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'boolean' } }, 'true'),
      { ok: true, value: true },
    );
    assert.deepEqual(
      wb.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'object' } }, '{"timeout_secs":30}'),
      { ok: true, value: { timeout_secs: 30 } },
    );
    assert.equal(
      wb.parseRecordMapEntryValue({ type: 'object', additionalProperties: { type: 'object' } }, '{"api_key":"[REDACTED]"}').ok,
      false,
    );

    // Secret scrubbing strips tokens from text and URLs without false-positive scrubbing of normal words.
    const dirty =
      'Failed in skills_dir/skill_name (sketchbook) with Bearer sk-live-abcdef0123456789, ghp_1234567890ab, AIzaSyA1234567890, and api_key="sk-test-secret-9999"';
    const clean = wb.scrubSecrets(dirty);
    assert.equal(clean.includes('sk-live-abcdef0123456789'), false);
    assert.equal(clean.includes('ghp_1234567890ab'), false);
    assert.equal(clean.includes('AIzaSyA1234567890'), false);
    assert.equal(clean.includes('sk-test-secret-9999'), false);
    assert.equal(clean.includes('skills_dir/skill_name (sketchbook)'), true);
    const cleanUrl = wb.sanitizeFeedbackUrl('http://127.0.0.1:7700/?view=settings&token=supersecret123&auth_token=xyz');
    assert.equal(cleanUrl.includes('supersecret123'), false);
    assert.equal(cleanUrl.includes('xyz'), false);
    assert.ok(cleanUrl.includes('view=settings'));
  });

  it('7. passes static architectural hygiene gates across plugins/workbench/ui/*.{ts,css} & default.layout.json', () => {
    const tsFiles = readdirSync(WB_UI).filter((f) => f.endsWith('.ts')).sort();
    const cssFiles = readdirSync(WB_UI).filter((f) => f.endsWith('.css')).sort();
    assert.deepEqual(tsFiles, ['boot.ts', 'bottombar.ts', 'feedback.ts', 'index.ts', 'omnibox.ts', 'settings.ts', 'shell.ts', 'topbar.ts']);
    assert.deepEqual(cssFiles, ['bottombar.css', 'feedback.css', 'omnibox.css', 'settings.css', 'shell.css', 'topbar.css']);

    for (const file of tsFiles) {
      const src = readFileSync(resolve(WB_UI, file), 'utf8');
      assert.equal(/attachShadow|shadowRoot/.test(src), false, `${file}: forbidden Shadow DOM`);
      assert.equal(/\.innerHTML\b|\.outerHTML\s*=|insertAdjacentHTML|document\.write/.test(src), false, `${file}: forbidden HTML sink`);
      assert.equal(/\beval\s*\(|new\s+Function\b/.test(src), false, `${file}: forbidden dynamic code`);
      assert.equal(/@ts-(?:ignore|expect-error|nocheck)/.test(src), false, `${file}: forbidden @ts-* suppression`);
      assert.equal(/:\s*any\b|<any>|as\s+any\b/.test(src), false, `${file}: forbidden any type`);
      assert.equal(/setAttribute\(\s*['"]style['"]|\.cssText\b/.test(src), false, `${file}: forbidden CSP-unsafe inline style attr`);
      assert.equal(/plugins\/(?!workbench)/.test(src), false, `${file}: forbidden cross-plugin import`);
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

    // Verify ui/dist/asset_manifest.json remains 100% free of plugin assets.
    const manifest = JSON.parse(readFileSync(resolve(REPO_ROOT, 'ui/dist/asset_manifest.json'), 'utf8')) as {
      assets: Record<string, unknown>;
    };
    for (const key of Object.keys(manifest.assets)) {
      assert.equal(key.startsWith('ui/'), true, `unexpected manifest key ${key}`);
      assert.equal(key.includes('workbench'), false, `plugin key leaked into ui/dist/asset_manifest.json: ${key}`);
    }
  });

  it('8. guards onAuthRequired via /api/auth/status: 0 reload on non-auth 403 or stale SharedWorker latch, 1-shot reload on 401/unauthenticated', async () => {
    const { createStoreTransport } = await import('../../../../ui/core/transports/dist/store.js');
    const { createSseMuxHub } = await import('../../../../ui/core/transports/dist/sse_worker.js');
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

  it('9. enforces omnibox opt-in gating, layout label/route hygiene, iconful slash aliases & concise single-line placeholders (task-6240 R1, task-6264, task-40)', () => {
    assert.equal(wb.OMNI_PLACEHOLDER, 'Message \u00b7 ? \u00b7 / \u00b7 @');
    assert.ok(wb.OMNI_PLACEHOLDER.length <= 32 && !wb.OMNI_PLACEHOLDER.includes('\n'), 'omni placeholder must stay succinct single-line');
    assert.equal(wb.THREAD_PLACEHOLDER, 'Reply \u00b7 ? \u00b7 / \u00b7 @');
    for (const sym of ['?', '/', '@']) {
      assert.ok(wb.OMNI_PLACEHOLDER.includes(sym), `omni placeholder must reveal ${sym}`);
      assert.ok(wb.THREAD_PLACEHOLDER.includes(sym), `thread placeholder must reveal ${sym}`);
    }
    for (const removed of ['>', '#', ':']) {
      assert.equal(wb.OMNI_PLACEHOLDER.includes(removed), false, `omni placeholder must not advertise ${removed}`);
      assert.equal(wb.THREAD_PLACEHOLDER.includes(removed), false, `thread placeholder must not advertise ${removed}`);
    }

    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    const omniSrc = readFileSync(resolve(WB_UI, 'omnibox.ts'), 'utf8');

    // Every CORE_SLASH_ALIASES entry carries an icon, and plugin-backed aliases declare requiresPlugin.
    const coreAliasMatch = shellSrc.match(/const CORE_SLASH_ALIASES[\s\S]*?\n\];/);
    assert.ok(coreAliasMatch, 'CORE_SLASH_ALIASES block must exist');
    const aliasBlock = coreAliasMatch![0];
    assert.ok(aliasBlock.includes("slash: 'motion'"), 'CORE_SLASH_ALIASES must include /motion');
    assert.ok(aliasBlock.includes("requiresPlugin: 'models'"), 'models aliases must declare requiresPlugin');
    assert.ok(aliasBlock.includes("requiresPlugin: 'swarm'"), 'swarm aliases must declare requiresPlugin');
    assert.ok(aliasBlock.includes("requiresPlugin: 'feedback'"), 'feedback alias must declare requiresPlugin');

    // Opt-in boundary: non-opted-in plugins cannot register omnibox providers or expose commands in omnibox.
    assert.ok(shellSrc.includes('entry.omnibox?.enabled === true'), 'shell.ts must enforce omnibox.enabled === true');
    assert.ok(shellSrc.includes('registerOmniboxProvider: () => () => {}'), 'shell.ts must no-op omnibox providers for non-opted-in plugins');
    assert.ok(shellSrc.includes('omnibox: false'), 'shell.ts must clamp expose.omnibox=false for non-opted-in plugin commands');
    assert.ok(shellSrc.includes("badge: 'Layout'"), 'layout items must use clean Layout badge');
    assert.equal(/label:\s*`Layout:\s*\$\{title\}`/.test(shellSrc), false, 'layout labels must not duplicate "Layout: " prefix');
    assert.ok(shellSrc.includes("id: 'workbench.omnibox.layouts',\n    triggers: ['?'],"), 'layout provider must fold into ? general search only');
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
    assert.equal(wb.FEEDBACK_BUTTON_ID, 'imp-wb-feedback-btn');
    assert.equal(wb.FEEDBACK_DIALOG_ID, 'workbench-feedback-dialog');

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

    const right = root.children[0]!.children[1]!;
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

  it('11. enforces hot-reload CSS swap, EC2 sessionStorage loop guard, EC3 busy deferral, SW purge & /api/version resume (task-6314)', async () => {
    const { signal } = await import('../../../../ui/core/dist/reactive.js');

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

    // (b) CSS-only change swaps stylesheets in place with 0 reload and 0 updateAvailable banner.
    {
      const storage = makeMemStorage();
      const updateAvailable = signal<string | null>(null);
      const swaps: string[] = [];
      let reloads = 0;
      const ctrl = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        isBusy: () => false,
        flushDraft: () => {},
        swapStylesheets: (v) => { swaps.push(v); },
        performReload: async () => { reloads++; },
        updateAvailable,
        storage,
      });
      assert.equal(ctrl.handleServerBuild('aaaa1111cccc3333'), 'css_swapped');
      assert.deepEqual(swaps, ['aaaa1111cccc3333']);
      assert.equal(reloads, 0);
      assert.equal(updateAvailable.value, null);
      assert.equal(ctrl.handleServerBuild('aaaa1111cccc3333'), 'noop');
    }

    // (c) EC2 loop guard: auto-reloads ONCE for a new non-CSS build; stale post-reload HTML
    //     triggers loop_guarded + updateAvailable instead of looping.
    {
      const storage = makeMemStorage();
      const updateAvailable = signal<string | null>(null);
      let draftsFlushed = 0;
      let reloads = 0;
      const ctrl1 = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        isBusy: () => false,
        flushDraft: () => { draftsFlushed++; },
        swapStylesheets: () => {},
        performReload: async () => { reloads++; },
        updateAvailable,
        storage,
      });
      assert.equal(ctrl1.handleServerBuild('dddd4444bbbb2222'), 'reloading');
      assert.equal(draftsFlushed, 1);
      assert.equal(reloads, 1);
      assert.equal(storage.getItem(wb.AUTO_RELOAD_STORAGE_KEY), 'dddd4444bbbb2222');

      const updateAvailable2 = signal<string | null>(null);
      let reloads2 = 0;
      const ctrl2 = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        isBusy: () => false,
        flushDraft: () => {},
        swapStylesheets: () => {},
        performReload: async () => { reloads2++; },
        updateAvailable: updateAvailable2,
        storage,
      });
      assert.equal(ctrl2.handleServerBuild('dddd4444bbbb2222'), 'loop_guarded');
      assert.equal(reloads2, 0);
      assert.equal(updateAvailable2.value, 'dddd4444bbbb2222');

      const ctrl3 = wb.createHotReloadController({
        loadedBuildId: 'dddd4444bbbb2222',
        hasExplicitLoadedId: true,
        isBusy: () => false,
        flushDraft: () => {},
        swapStylesheets: () => {},
        performReload: async () => {},
        updateAvailable: signal<string | null>(null),
        storage,
      });
      assert.equal(ctrl3.handleServerBuild('dddd4444bbbb2222'), 'noop');
      assert.equal(storage.getItem(wb.AUTO_RELOAD_STORAGE_KEY), null);
    }

    // (d) EC3 busy-state deferral: typing or open modal defers auto-reload, persists drafts,
    //     sets updateAvailable, and manualReload() applies on demand.
    {
      const storage = makeMemStorage();
      const updateAvailable = signal<string | null>(null);
      let busy = true;
      let draftsFlushed = 0;
      let reloads = 0;
      const ctrl = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        isBusy: () => busy,
        flushDraft: () => { draftsFlushed++; },
        swapStylesheets: () => {},
        performReload: async () => { reloads++; },
        updateAvailable,
        storage,
      });
      assert.equal(ctrl.handleServerBuild('eeee5555bbbb2222'), 'deferred');
      assert.equal(draftsFlushed, 1);
      assert.equal(reloads, 0);
      assert.equal(updateAvailable.value, 'eeee5555bbbb2222');

      await ctrl.manualReload();
      assert.equal(draftsFlushed, 2);
      assert.equal(reloads, 1);
      busy = false;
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

    // (f) checkVersionOnResume triggers hot-reload on newer uiBuildId and throttles rapid calls.
    {
      const storage = makeMemStorage();
      const updateAvailable = signal<string | null>(null);
      let reloads = 0;
      let fetches = 0;
      let clock = 10_000;
      const ctrl = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        isBusy: () => false,
        flushDraft: () => {},
        swapStylesheets: () => {},
        performReload: async () => { reloads++; },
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
      assert.equal(outcome, 'reloading');
      assert.equal(reloads, 1);
      clock += 100;
      assert.equal(await ctrl.checkVersionOnResume(), 'noop');
      assert.equal(fetches, 1);
    }
  });

  it('12. enforces mobile detail back-chrome subtraction, aria-disabled back button & cold deep-link detail routes (task-6324)', () => {
    const uiDir = resolve(HERE, '..');
    const repoRoot = resolve(HERE, '../../../..');
    const bottombarSrc = readFileSync(resolve(uiDir, 'bottombar.ts'), 'utf8');
    const shellSrc = readFileSync(resolve(uiDir, 'shell.ts'), 'utf8');
    const agentsCss = readFileSync(resolve(repoRoot, 'plugins/swarm/ui/agents.css'), 'utf8');
    const agentsPetSrc = readFileSync(resolve(repoRoot, 'plugins/swarm/ui/agents_pet.ts'), 'utf8');
    const quotaCss = readFileSync(resolve(repoRoot, 'plugins/models/ui/quota.css'), 'utf8');
    const quotaDrawerSrc = readFileSync(resolve(repoRoot, 'plugins/models/ui/quota_drawer.ts'), 'utf8');

    assert.match(bottombarSrc, /back\.button\.setAttribute\('aria-disabled',\s*canBack \? 'false' : 'true'\)/);
    assert.match(shellSrc, /hasDetailRoute/);
    assert.match(shellSrc, /p\.view === 'quota' && \(p\.focus\.length > 0 \|\| p\.pool\.length > 0 \|\| p\.model\.length > 0\)/);
    assert.match(shellSrc, /p\.view === 'settings' && p\.section\.length > 0/);
    assert.match(agentsCss, /@media\s*\(max-width:\s*47\.99rem\)[\s\S]*?:scope\[data-mode='detail'\][\s\S]*?padding-block-start:\s*var\(--imp-space-2\)/);
    assert.match(agentsCss, /@media\s*\(max-width:\s*47\.99rem\)[\s\S]*?\.swarm-agent-detail > imp-stack > nav\s*\{\s*display:\s*none;\s*\}/);
    assert.match(agentsPetSrc, /agent:\s*'',\s*\n\s*focus:\s*''/);
    assert.match(quotaCss, /:scope\[data-detail-open='true'\] > :not\(imp-models-quota-drawer\)\s*\{\s*display:\s*none;\s*\}/);
    assert.match(quotaCss, /:scope\[data-mobile-docked='true'\] > imp-drawer\[pin='docked'\] > \.imp-drawer-head/);
    assert.match(quotaDrawerSrc, /resolveViewportTier/);
  });

  it('13. builds accessible clickable breadcrumbs for all detail & list routes with stale-override rejection (task-6326)', () => {
    const popped: wb.WorkbenchViewId[] = [];
    const patched: Array<Partial<wb.WorkbenchParams>> = [];
    const actions = {
      onPopDetail: (v: wb.WorkbenchViewId) => { popped.push(v); },
      onPatchParams: (p: Partial<wb.WorkbenchParams>) => { patched.push(p); },
    };
    const mk = (patch: Partial<wb.WorkbenchParams>): wb.WorkbenchParams =>
      Object.freeze({ ...wb.DEFAULT_WORKBENCH_PARAMS, ...patch });

    // List views emit single-segment captions with zero parent button.
    for (const [view, label] of [['chat', 'Chat'], ['quota', 'Quota'], ['agents', 'Agents'], ['settings', 'Settings']] as const) {
      const crumbs = wb.buildWorkbenchBreadcrumbs(mk({ view }), {}, null, actions);
      assert.equal(crumbs.length, 1);
      assert.equal(crumbs[0]!.label, label);
      assert.equal(crumbs[0]!.onActivate, undefined);
    }

    // Agent detail: normalizes @/agent: prefix, accepts matching override, rejects stale override.
    const agentCrumbs = wb.buildWorkbenchBreadcrumbs(mk({ view: 'agents', agent: 'agent:lead' }), {}, null, actions);
    assert.deepEqual(agentCrumbs.map((c) => c.label), ['Agents', '@lead']);
    agentCrumbs[0]!.onActivate?.();
    assert.deepEqual(popped, ['agents']);

    const staleAgent = wb.buildWorkbenchBreadcrumbs(
      mk({ view: 'agents', agent: 'worker2' }),
      { agents: { view: 'agents', keys: ['lead'], segments: [{ label: '@lead' }] } },
      null,
      actions,
    );
    assert.deepEqual(staleAgent.map((c) => c.label), ['Agents', '@worker2']);

    // Quota detail: resolves human displayName + 3-segment Pool -> Model breadcrumb with middle patch action.
    const quotaCrumbs = wb.buildWorkbenchBreadcrumbs(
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
      null,
      actions,
    );
    assert.deepEqual(quotaCrumbs.map((c) => c.label), ['Quota', 'Anthropic Sonnet Guarded', 'Claude Sonnet 4.6']);
    quotaCrumbs[1]!.onActivate?.();
    assert.deepEqual(patched, [{ focus: 'anthropic:api:sonnet-tier4', model: '' }]);

    // Chat thread: defaults to 'Thread' (never raw internal ID) and honors resolved subject + reply meta.
    const fallbackThread = wb.buildWorkbenchBreadcrumbs(mk({ view: 'chat', thread: 'node-1797723096653-abc' }), {}, null, actions);
    assert.deepEqual(fallbackThread.map((c) => c.label), ['Chat', 'Thread']);
    const titledThread = wb.buildWorkbenchBreadcrumbs(
      mk({ view: 'chat', thread: 'node-1797723096653-abc' }),
      { chat: { view: 'chat', keys: ['node-1797723096653-abc'], segments: [{ label: 'Release checklist', meta: '2 replies' }] } },
      null,
      actions,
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
    const secCrumbs = wb.buildWorkbenchBreadcrumbs(mk({ view: 'settings', section: 'models' }), {}, snap, actions);
    assert.deepEqual(secCrumbs.map((c) => c.label), ['Settings', 'Models & Providers']);
    secCrumbs[0]!.onActivate?.();
    assert.deepEqual(popped, ['agents', 'settings']);

    // Multi-channel Chat breadcrumbs: `Chat > main`, `Chat > imp::flywheel`, and
    // `Chat > imp::flywheel > <thread>` (middle segment returns to `imp::flywheel`, root to `main`).
    patched.length = 0;
    const mainChCrumbs = wb.buildWorkbenchBreadcrumbs(
      mk({ view: 'chat', channel: '' }),
      { chat: { view: 'chat', keys: ['channel:main'], segments: [{ label: 'main' }] } },
      null,
      actions,
    );
    assert.deepEqual(mainChCrumbs.map((c) => c.label), ['Chat', 'main']);

    const pluginChCrumbs = wb.buildWorkbenchBreadcrumbs(
      mk({ view: 'chat', channel: 'imp::flywheel' }),
      { chat: { view: 'chat', keys: ['channel:imp::flywheel'], segments: [{ label: 'imp::flywheel' }] } },
      null,
      actions,
    );
    assert.deepEqual(pluginChCrumbs.map((c) => c.label), ['Chat', 'imp::flywheel']);
    pluginChCrumbs[0]!.onActivate?.();
    assert.deepEqual(patched, [{ channel: '', thread: '' }]);

    const pluginThreadCrumbs = wb.buildWorkbenchBreadcrumbs(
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
      null,
      actions,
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
    const fallbackPluginThread = wb.buildWorkbenchBreadcrumbs(
      mk({ view: 'chat', channel: 'imp::flywheel', thread: 'msg-fw-2' }),
      {},
      null,
      actions,
    );
    assert.deepEqual(fallbackPluginThread.map((c) => c.label), ['Chat', 'imp::flywheel', 'Thread']);

    // URL parse/serialize round-trips `imp::flywheel` (both literal and percent-encoded) and omits `main`.
    const parsedRaw = wb.parseWorkbenchParams(new URLSearchParams('view=chat&channel=imp::flywheel'));
    assert.equal(parsedRaw.channel, 'imp::flywheel');
    const parsedEnc = wb.parseWorkbenchParams(new URLSearchParams('view=chat&channel=imp%3A%3Aflywheel'));
    assert.equal(parsedEnc.channel, 'imp::flywheel');
    const parsedMain = wb.parseWorkbenchParams(new URLSearchParams('view=chat&channel=MAIN'));
    assert.equal(parsedMain.channel, '');
    const ser = wb.serializeWorkbenchParams(new URLSearchParams(), parsedRaw);
    assert.equal(ser.get('channel'), 'imp::flywheel');
    const serMain = wb.serializeWorkbenchParams(new URLSearchParams('channel=imp::flywheel'), parsedMain);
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
    const soloChat = wb.buildWorkbenchBreadcrumbs(mk({ view: 'chat' }), {}, null, actions, viewActions);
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
      const crumbs = wb.buildWorkbenchBreadcrumbs(mk({ view }), {}, null, actions, viewActions);
      assert.equal(crumbs[0]!.action, undefined, `${view} must not inherit chat view action`);
      assert.equal(crumbs[0]!.onActivate, undefined);
    }
    const plainChat = wb.buildWorkbenchBreadcrumbs(mk({ view: 'chat' }), {}, null, actions, {});
    assert.equal(plainChat[0]!.action, undefined);
    assert.equal(plainChat[0]!.onActivate, undefined);

    // Plugin isolation: workbench topbar/shell/index never import plugins/swarm/ui.
    for (const f of ['topbar.ts', 'shell.ts', 'index.ts']) {
      const src = readFileSync(resolve(WB_UI, f), 'utf8');
      assert.doesNotMatch(src, /from\s+['"][^'"]*swarm/i, `${f} must not import plugins/swarm`);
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
    const titleNav = bar.children[0]!;
    const crumbList = titleNav.children[0]!;
    const right = bar.children[1]!;
    assert.equal(right.className, 'imp-wb-topbar-right');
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
    const btn2 = root2.children[0]!.children[1]!.children[1]!;
    assert.equal(btn2.hidden, false);
    btn2.fireClick(0);
    btn2.fireClick(0);
    assert.deepEqual(dispatched, [{ id: 'workbench.reload', source: 'keyboard' }]);
    assert.equal(btn2.disabled, true);
    assert.equal(btn2.getAttribute('aria-busy'), 'true');
    ac2.abort();

    // Hot-reload controller clears a server-reported update if server reverts to loadedBuildId,
    // without clearing an independent Service Worker update indicator.
    {
      const upd = signal<string | null>(null);
      const ctrl = wb.createHotReloadController({
        loadedBuildId: 'aaaa1111bbbb2222',
        hasExplicitLoadedId: true,
        isBusy: () => true,
        flushDraft: () => {},
        swapStylesheets: () => {},
        performReload: async () => {},
        updateAvailable: upd,
        storage: null,
      });
      assert.equal(ctrl.handleServerBuild('eeee5555bbbb2222'), 'deferred');
      assert.equal(upd.value, 'eeee5555bbbb2222');
      assert.equal(ctrl.handleServerBuild('aaaa1111bbbb2222'), 'noop');
      assert.equal(upd.value, null, 'reverting to loadedBuildId clears server-reported update');
      upd.value = 'sw-waiting';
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

    // Canonical 64x64 glyph path, dot geometry, and cache revision stay verbatim aligned with ui/src/logo.rs.
    const logoRs = readFileSync(resolve(REPO_ROOT, 'ui/src/logo.rs'), 'utf8');
    assert.equal(
      logoRs.includes(`"${settings.LOGO_GLYPH_BODY_PATH}"`),
      true,
      'LOGO_GLYPH_BODY_PATH must match ui/src/logo.rs verbatim',
    );
    assert.equal(
      logoRs.includes(`pub const LOGO_ASSET_REV: &str = "${settings.LOGO_ASSET_REV}";`),
      true,
      'LOGO_ASSET_REV must match ui/src/logo.rs verbatim',
    );
    assert.equal(
      logoRs.includes(`LOGO_GLYPH_DOT_X: u32 = ${String(settings.LOGO_GLYPH_DOT.x)};`)
        && logoRs.includes(`LOGO_GLYPH_DOT_Y: u32 = ${String(settings.LOGO_GLYPH_DOT.y)};`)
        && logoRs.includes(`LOGO_GLYPH_DOT_SIZE: u32 = ${String(settings.LOGO_GLYPH_DOT.width)};`)
        && settings.LOGO_GLYPH_DOT.width === settings.LOGO_GLYPH_DOT.height
        && logoRs.includes(`LOGO_GLYPH_DOT_RX: u32 = ${String(settings.LOGO_GLYPH_DOT.rx)};`),
      true,
      'LOGO_GLYPH_DOT must match ui/src/logo.rs verbatim',
    );

    // Superseded static logo assets are removed from ui/static/.
    for (const removed of [
      'icon.svg',
      'favicon.ico',
      'apple-touch-icon.png',
      'icon-192.png',
      'icon-512.png',
      'icon-512-maskable.png',
    ]) {
      assert.equal(existsSync(resolve(REPO_ROOT, 'ui/static', removed)), false, `stale ui/static/${removed} must be deleted`);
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
    assert.equal(settings.logoCacheKey('#fff', '#18181B'), 'ffffff-18181b-r2');
    assert.equal(settings.logoCacheKey('#fff', 'nope'), null);

    // Live DOM update of <link rel="icon">, <link rel="apple-touch-icon">, and [data-imp-logo-mark].
    const mkEl = (initial: Record<string, string> = {}, children: Record<string, Array<{ setAttribute(k: string, v: string): void; getAttribute(k: string): string | null }>> = {}) => {
      const attrs = new Map<string, string>(Object.entries(initial));
      return {
        attrs,
        getAttribute: (k: string) => attrs.get(k) ?? null,
        setAttribute: (k: string, v: string) => { attrs.set(k, v); },
        querySelectorAll: (sel: string) => children[sel] ?? [],
      };
    };
    const png192Link = mkEl({ rel: 'icon', type: 'image/png', sizes: '192x192', href: '/icon-192.png?v=fafaf9-18181b-r2' });
    const png512Link = mkEl({ rel: 'icon', type: 'image/png', sizes: '512x512', href: '/icon-512.png?v=fafaf9-18181b-r2' });
    const svgLink = mkEl({ rel: 'icon', type: 'image/svg+xml', sizes: 'any', href: '/favicon.svg?v=fafaf9-18181b-r2' });
    const icoLink = mkEl({ rel: 'icon', type: 'image/x-icon', href: '/favicon.ico?v=fafaf9-18181b-r2' });
    const appleLink = mkEl({ rel: 'apple-touch-icon', sizes: '180x180', href: '/apple-touch-icon.png?v=fafaf9-18181b-r2' });
    const imgMark = mkEl({ src: '/favicon.svg?v=fafaf9-18181b-r2' });
    const bgPart = mkEl();
    const fgPart = mkEl();
    const ringPart = mkEl();
    const svgMark = mkEl({}, {
      '[data-logo-part="bg"]': [bgPart],
      '[data-logo-part="fg"]': [fgPart],
      '[data-logo-part="ring"]': [ringPart],
    });
    const fakeDoc = {
      head: { append: () => { throw new Error('should reuse existing icon link'); } },
      createElement: () => mkEl(),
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
    assert.equal(svgLink.getAttribute('href'), '/favicon.svg?v=fafaf9-18181b-r2');

    // Light background gets subtle black inset hairline; PNG icon links keep type/sizes.
    assert.equal(settings.applyLogoColorsToDocument('#111', '#f8f5ef', fakeDoc), true);
    assert.equal(png192Link.getAttribute('href'), '/icon-192.png?v=111111-f8f5ef-r2');
    assert.equal(png192Link.getAttribute('type'), 'image/png');
    assert.equal(png192Link.getAttribute('sizes'), '192x192');
    assert.equal(png512Link.getAttribute('href'), '/icon-512.png?v=111111-f8f5ef-r2');
    assert.equal(png512Link.getAttribute('type'), 'image/png');
    assert.equal(svgLink.getAttribute('href'), '/favicon.svg?v=111111-f8f5ef-r2');
    assert.equal(svgLink.getAttribute('sizes'), 'any');
    assert.equal(icoLink.getAttribute('href'), '/favicon.ico?v=111111-f8f5ef-r2');
    assert.equal(appleLink.getAttribute('href'), '/apple-touch-icon.png?v=111111-f8f5ef-r2');
    assert.equal(imgMark.getAttribute('src'), '/favicon.svg?v=111111-f8f5ef-r2');
    assert.equal(bgPart.getAttribute('fill'), '#f8f5ef');
    assert.equal(fgPart.getAttribute('fill'), '#111111');
    assert.equal(ringPart.getAttribute('stroke'), 'black');
    assert.equal(ringPart.getAttribute('stroke-opacity'), '0.14');

    // Dark background gets subtle white inset hairline; mid-tone omits hairline.
    assert.equal(settings.applyLogoColorsToDocument('#fafaf9', '#18181b', fakeDoc), true);
    assert.equal(ringPart.getAttribute('stroke'), 'white');
    assert.equal(ringPart.getAttribute('stroke-opacity'), '0.16');
    assert.equal(settings.applyLogoColorsToDocument('#ffffff', '#3b82f6', fakeDoc), true);
    assert.equal(ringPart.getAttribute('stroke'), 'none');

    // Missing <link rel="icon"> is created in document.head with sizes="any".
    const appended: Array<ReturnType<typeof mkEl>> = [];
    const emptyDoc = {
      head: { append: (el: ReturnType<typeof mkEl>) => { appended.push(el); } },
      createElement: () => mkEl(),
      querySelectorAll: () => [],
    } as unknown as Document;
    assert.equal(settings.applyLogoColorsToDocument('#fef3c7', '#1e3a5f', emptyDoc), true);
    assert.equal(appended.length, 1);
    assert.equal(appended[0]!.getAttribute('href'), '/favicon.svg?v=fef3c7-1e3a5f-r2');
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
    const right = bar.children[1]!;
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
    assert.equal(bar.children.length, 3);
    const tabsEl = bar.children[1]!;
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
    assert.equal(bar.children.length, 2, 'depth>1 detaches inline view-tabs so detail breadcrumb gets full width');
    assert.equal(bar.dataset['hasTabs'], undefined);
    assert.equal(tabsEl.hasAttribute('data-fade-start'), false);
    assert.equal(tabsEl.hasAttribute('data-fade-end'), false);
    breadcrumbs.value = [{ label: 'Quota' }];
    assert.equal(bar.children.length, 3, 'returning to depth=1 restores inline view-tabs');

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
    assert.equal(bar.children.length, 2);
    ac.abort();
  });

  it('20. renders shared upper-right Chat unread count badge (0-hide, 99+ cap, preserveDom, aria-label) and deduplicates shell unread tracking (task-29)', async () => {
    const { signal } = await import('@imp/core/reactive');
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

    // Shell-level fallback unread tracker: dedupes replays/edits, ignores own/outbound/pinned/other-channel posts, clears cleanly.
    const tracker = wb.createShellUnreadTracker();
    const away = { activeChannel: '', viewerUserName: 'alex', isReadingAtBottom: false };
    const pinned = { activeChannel: '', viewerUserName: 'alex', isReadingAtBottom: true };
    type UnreadNode = import('../index.ts').ShellUnreadNodeInput;
    const mkMsg = (id: string, body: Record<string, unknown>, extra: Partial<UnreadNode> = {}): UnreadNode => ({
      id, tags: ['message'], body, version: 1, ...extra,
    });
    assert.equal(tracker.observe(mkMsg('m1', { author: 'agent:lead', text: 'hi' }), pinned), 0, 'pinned at bottom is read');
    assert.equal(tracker.observe(mkMsg('m1', { author: 'agent:lead', text: 'hi' }), away), 0, 'replay of seen message ignored');
    assert.equal(tracker.observe(mkMsg('m2', { author: 'agent:lead', text: 'new 1' }), away), 1);
    assert.equal(tracker.observe(mkMsg('m2', { author: 'agent:lead', text: 'new 1 edit' }, { version: 2 }), away), 1, 'duplicate/edit not double-counted');
    assert.equal(tracker.observe(mkMsg('m-old', { author: 'agent:lead', text: 'edited' }, { version: 2 }), away), 1, 'pre-existing edit ignored');
    assert.equal(tracker.observe(mkMsg('m-self', { author: 'human:alex', text: 'mine' }), away), 1, 'own author ignored');
    assert.equal(tracker.observe(mkMsg('m-owner', { author: 'human:owner', text: 'mine' }), away), 1, 'generic human owner ignored');
    tracker.noteOutbound('op-1');
    assert.equal(tracker.observe(mkMsg('m-op', { author: 'agent:relay', text: 'echo', client_op_id: 'op-1' }), away), 1, 'own outbound clientOpId ignored');
    assert.equal(tracker.observe(mkMsg('m-fw', { author: 'agent:worker', text: 'audit', channel: 'imp::flywheel' }, { tags: ['message', 'channel:imp::flywheel'] }), away), 1, 'inactive plugin channel ignored');
    assert.equal(tracker.observe(mkMsg('m-empty', { author: 'agent:lead', text: '   ' }), away), 1, 'empty message ignored');
    assert.equal(tracker.observe(mkMsg('m-pend', { author: 'agent:lead', text: 'wait', pending: true }), away), 1, 'pending message ignored');
    assert.equal(tracker.observe(mkMsg('m3', { author: 'agent:worker', text: 'new 2' }), away), 2);
    assert.equal(tracker.observe(mkMsg('m3', { author: 'agent:worker', text: 'new 2' }, { deleted: true }), away), 1, 'deleted message removed');
    assert.equal(tracker.clear(), 0);
    assert.equal(tracker.observe(mkMsg('m2', { author: 'agent:lead', text: 'new 1' }), away), 0, 'cleared message stays deduped');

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
      append(...nodes: FakeEl[]): void {
        for (const n of nodes) {
          if (n.parentNode) n.remove();
          n.parentNode = this;
          this.children.push(n);
        }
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
    const canGoBack = signal(false);
    const unreadMention = signal(false);
    const unreadCount = signal(0);
    const pendingRestartCount = signal(0);
    const keyboardOpen = signal(false);
    const ac = new AbortController();

    const mounted = wb.mountWorkbenchBottombar(root as unknown as HTMLElement, {
      view,
      canGoBack,
      unreadMention,
      unreadCount,
      pendingRestartCount,
      keyboardOpen,
      navigateView: () => {},
      dispatcher: { dispatch: async () => ({ ok: true, value: undefined }) } as unknown as Parameters<typeof wb.mountWorkbenchBottombar>[1]['dispatcher'],
      signal: ac.signal,
      railRoot: rail as unknown as HTMLElement,
    });

    const chatBtn = mounted.buttons.chat as unknown as FakeEl;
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
    assert.equal(badge.getAttribute('aria-hidden'), 'true');
    assert.equal(badge.hidden, true);
    assert.equal(badge.textContent, '');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat');
    assert.equal((mounted.navElement as unknown as FakeEl).parentNode, rail, 'desktop >=600px hosts unified nav in rail');

    unreadMention.value = true;
    unreadCount.value = 1;
    assert.equal(badge.hidden, false);
    assert.equal(badge.textContent, '1');
    assert.equal(pip.hidden, true, 'mention pip stays hidden when numeric unread badge is shown');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat \u00b7 1 unread message');
    assert.equal(wrap.children[1], badge, 'badge DOM node preserved in place');

    // Remains visible while on Chat if scrolled up (unreadCount > 0), and caps at 99+.
    view.value = 'chat';
    unreadCount.value = 142;
    assert.equal(badge.hidden, false);
    assert.equal(badge.textContent, '99+');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat \u00b7 142 unread messages');

    // Resize to mobile bottom bar preserves the exact same badge node & position contract.
    doc.defaultView.innerWidth = 443;
    for (const fn of doc.defaultView.listeners.get('resize') ?? []) fn({});
    assert.equal((mounted.navElement as unknown as FakeEl).parentNode, mounted.element as unknown as FakeEl);
    assert.equal(wrap.children[1], badge);

    unreadCount.value = 0;
    assert.equal(badge.hidden, true);
    assert.equal(badge.textContent, '');
    assert.equal(chatBtn.getAttribute('aria-label'), 'Chat');
    ac.abort();

    // Shared upper-right badge contract across ui/components/badge.css, bottombar.css, and swarm agents_pet.
    const badgeCss = readFileSync(resolve(REPO_ROOT, 'ui/components/badge.css'), 'utf8');
    const petCss = readFileSync(resolve(REPO_ROOT, 'plugins/swarm/ui/agents_pet.css'), 'utf8');
    const petTs = readFileSync(resolve(REPO_ROOT, 'plugins/swarm/ui/agents_pet.ts'), 'utf8');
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
    const { createState } = await import('../../../../ui/core/state.ts');
    const { createMemoryTransport } = await import('../../../../ui/core/transports/memory.ts');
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
      '/api/feed?thread_root_id=missing&limit=50',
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
});
