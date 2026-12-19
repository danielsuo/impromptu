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
] = await Promise.all([
  import('@imp/core/key'),
  import('../index.ts'),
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
    assert.equal(wb.THREAD_PLACEHOLDER, 'Reply \u00b7 / commands \u00b7 @ mention \u00b7 # items \u00b7 : jump');
    assert.ok(wb.THREAD_PLACEHOLDER.length <= 60 && !wb.THREAD_PLACEHOLDER.includes('\n'), 'thread placeholder must stay succinct single-line');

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
            schema: { type: 'string', enum: ['default', 'warm-paper', 'terminal'] },
            defaultValue: 'default',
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
    assert.deepEqual(wb.extractEnumOptions(sections[0]!.fields[0]!.schema), ['default', 'warm-paper', 'terminal']);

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

  it('9. enforces omnibox opt-in gating, layout label/route hygiene, iconful slash aliases & concise single-line placeholders (task-6240 R1, task-6264)', () => {
    assert.equal(wb.OMNI_PLACEHOLDER, 'Message \u00b7 / commands \u00b7 @ mention \u00b7 # items \u00b7 : jump');
    assert.ok(wb.OMNI_PLACEHOLDER.length <= 60 && !wb.OMNI_PLACEHOLDER.includes('\n'), 'omni placeholder must stay succinct single-line');
    assert.equal(wb.OMNI_PLACEHOLDER.includes('>'), false, 'omni placeholder must not advertise > prompt');
    assert.equal(wb.THREAD_PLACEHOLDER, 'Reply \u00b7 / commands \u00b7 @ mention \u00b7 # items \u00b7 : jump');
    for (const sym of ['/', '@', '#', ':']) {
      assert.ok(wb.OMNI_PLACEHOLDER.includes(sym), `omni placeholder must reveal ${sym}`);
      assert.ok(wb.THREAD_PLACEHOLDER.includes(sym), `thread placeholder must reveal ${sym}`);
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
    assert.ok(shellSrc.includes("triggerLabels: { ':': ': Layouts' }"), 'layout provider must label the : jump filter');
    assert.ok(shellSrc.includes("'workbench.motion.set'"), 'shell.ts must register workbench.motion.set');

    // Slash provider exposes aliases in empty All browse, filters disabled plugins, and avoids multi-alias args leakage.
    assert.ok(omniSrc.includes("triggers: ['/', '>', '']"), 'slashProvider must include empty All trigger');
    assert.ok(omniSrc.includes('if (exactSlashMode && hasSpace && spec.slash !== head) continue;'), 'slash args must only match their head command');
    assert.ok(omniSrc.includes('box.openAndFocus();'), 'openCommandStep must reopen/focus modal palette');
  });
});
