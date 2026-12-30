// Unit & behavioral tests for `composer_audience.ts` + `People only` badge rendering in `message_body.ts`.

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { gzipSync } from 'node:zlib';

const HERE = dirname(fileURLToPath(import.meta.url));
const SWARM_UI_ROOT = resolve(HERE, '..');
const REPO_ROOT = resolve(SWARM_UI_ROOT, '../../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      const sub = specifier.slice('@imp/core/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'core', sub)).href, context);
    }
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme/index.ts')).href, context);
    }
    if (specifier.startsWith('@imp/theme/')) {
      const sub = specifier.slice('@imp/theme/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'theme', sub)).href, context);
    }
    if (specifier.startsWith('@imp/components/')) {
      const sub = specifier.slice('@imp/components/'.length).replace(/\.js$/, '.ts');
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'components', sub)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const baseDir = dirname(fileURLToPath(context.parentURL));
      if (specifier.endsWith('.js')) {
        const ts = resolve(baseDir, specifier.replace(/\.js$/, '.ts'));
        if (existsSync(ts)) return nextResolve(pathToFileURL(ts).href, context);
      } else if (!extname(specifier)) {
        const ts = resolve(baseDir, `${specifier}.ts`);
        if (existsSync(ts)) return nextResolve(pathToFileURL(ts).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

if (typeof (globalThis as Record<string, unknown>)['HTMLElement'] === 'undefined') {
  Object.assign(globalThis, { HTMLElement: class {} });
}

class FakeEl {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly style: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly children: FakeEl[] = [];
  readonly listeners = new Map<string, Array<() => void>>();
  className = '';
  hidden = false;
  title = '';
  variant = '';
  size = '';
  tone = '';
  author = '';
  authorBadge = '';
  avatar = '';
  timestamp: unknown = 0;
  status = 'sent';
  pending = false;
  tainted = false;
  replyCount = 0;
  body = '';
  private _text = '';

  constructor(tagName: string, doc: FakeDoc) {
    this.tagName = tagName.toLowerCase();
    this.ownerDocument = doc;
  }

  get textContent(): string {
    return this._text || this.children.map((c) => c.textContent).join('');
  }
  set textContent(v: string) {
    this._text = v;
  }

  setAttribute(k: string, v: string): void {
    this.attrs.set(k, v);
  }
  getAttribute(k: string): string | null {
    return this.attrs.get(k) ?? null;
  }
  hasAttribute(k: string): boolean {
    return this.attrs.has(k);
  }
  appendChild(c: FakeEl): FakeEl {
    this.children.push(c);
    return c;
  }
  append(...cs: FakeEl[]): void {
    this.children.push(...cs);
  }
  addEventListener(ev: string, fn: () => void): void {
    const arr = this.listeners.get(ev) ?? [];
    arr.push(fn);
    this.listeners.set(ev, arr);
  }
  click(): void {
    for (const fn of this.listeners.get('click') ?? []) fn();
  }
  querySelector(sel: string): FakeEl | null {
    if (sel.includes('imp-message')) {
      return this.children.find((c) => c.tagName === 'imp-message') ?? null;
    }
    return null;
  }
  querySelectorAll(): FakeEl[] {
    return [];
  }
}

class FakeDoc {
  readonly storage = new Map<string, string>();
  readonly defaultView = {
    location: { search: '' },
    addEventListener: () => {},
    removeEventListener: () => {},
    localStorage: {
      getItem: (k: string) => this.storage.get(k) ?? null,
      setItem: (k: string, v: string) => {
        this.storage.set(k, v);
      },
    },
  };
  createElement(tag: string): FakeEl {
    return new FakeEl(tag, this);
  }
  createTextNode(text: string): FakeEl {
    const el = new FakeEl('#text', this);
    el.textContent = text;
    return el;
  }
}

import type { MutateInput, NodeRecord } from '../../../../clients/web/core/state.ts';
import type { AnyUiState } from '../bus.ts';
import type { GraphMessage } from '../graph.ts';

const { signal } = await import('@imp/core/reactive.js');
const { createDispatcher } = await import('@imp/core/dispatch.js');
const { createState } = await import('@imp/core/state.js');
const { createMemoryTransport } = await import('@imp/core/transports/memory.js');
const { createWidgetRegistry } = await import('@imp/core/widgets.js');
const audienceMod = await import('../composer_audience.ts');
const {
  PEOPLE_ONLY_BADGE_LABEL,
  TAG_AUDIENCE_PEOPLE,
  createComposerAudienceController,
  isPeopleOnlyMessage,
  normalizeMessageAudience,
  resolveActiveHumanContext,
  resolveComposerAudienceDefault,
  wrapStateForPeopleAudience,
} = audienceMod;
const { acquireActivityPreviewStore } = await import('../activity_preview.ts');
const { SWARM_SEND_ARGS_SCHEMA: BUS_SEND_ARGS_SCHEMA, acquireSwarmBus, queryActors, queryNodes } = await import('../bus.ts');
const { SWARM_SEND_ARGS_SCHEMA: FEED_SEND_ARGS_SCHEMA } = await import('../feed.ts');
const { registerWidgets } = await import('../index.ts');
const { bindFeedAudience, resolveSwarmAudienceSend } = await import('../outbox.ts');
const { renderStreamRow } = await import('../message_body.ts');

function mkActor(id: string, opts?: { human?: boolean; updatedAt?: number }): NodeRecord {
  const isH = opts?.human ?? id.startsWith('human:');
  return {
    id,
    version: 1,
    created_at: 1_000,
    updated_at: opts?.updatedAt ?? 1_000,
    deleted: false,
    tags: isH ? ['actor', 'human'] : ['actor'],
    body: isH ? { user_name: id.replace(/^human:/, '') } : { role: 'worker' },
  };
}

function mkMsg(overrides: Partial<GraphMessage> = {}): GraphMessage {
  return {
    id: 'msg-1',
    author: 'alice',
    authorKind: 'human',
    channel: 'main',
    body: 'hello',
    createdAt: 1_000,
    tags: ['message'],
    about: [],
    mentions: [],
    cites: [],
    replyCount: 0,
    status: 'sent',
    pending: false,
    tainted: false,
    attachments: [],
    ...overrides,
  };
}

describe('packages/swarm/ui composer_audience & People only badge', () => {
  it('hides toggle in single-human sessions and shows it with >= 2 humans', () => {
    const doc = new FakeDoc();
    const ac = new AbortController();
    const ctrl = createComposerAudienceController(doc as unknown as Document, ac.signal, {
      deviceId: 'dev-1',
    });

    ctrl.sync({
      selfId: 'human:alice',
      actors: [mkActor('human:alice', { updatedAt: 10_000 }), mkActor('agent:worker1', { human: false })],
      messages: [],
      channel: 'main',
      threadId: '',
      nowMs: 10_500,
    });
    assert.equal((ctrl.el as unknown as FakeEl).hidden, true);
    assert.equal(ctrl.audience(), 'agent');

    ctrl.sync({
      selfId: 'human:alice',
      actors: [
        mkActor('human:alice', { updatedAt: 10_000 }),
        mkActor('human:bob', { updatedAt: 10_200 }),
      ],
      messages: [],
      channel: 'main',
      threadId: '',
      nowMs: 10_500,
    });
    assert.equal((ctrl.el as unknown as FakeEl).hidden, false);
    assert.equal(ctrl.audience(), 'people');
  });

  it('respects the no-rug-pull rule while defaulting newcomers to people', () => {
    const store = new Map<string, 'people' | 'agent'>();
    const wrapped = {
      get: (k: string) => store.get(k) ?? null,
      set: (k: string, v: 'people' | 'agent') => {
        store.set(k, v);
      },
    };

    // Alice starts alone -> latches `'agent'` on her scope.
    const a1 = resolveComposerAudienceDefault({
      store: wrapped,
      humanPrincipal: 'human:alice',
      deviceId: 'dev-a',
      scopeId: 'channel:main',
      activeHumanMembers: 1,
      otherHumanActive: false,
    });
    assert.equal(a1, 'agent');
    wrapped.set('swarm.composer_audience.v1:human:alice:dev-a:channel:main', 'agent');

    // Bob joins mid-session -> Alice's active `'agent'` selection is NOT rug-pulled!
    const a2 = resolveComposerAudienceDefault({
      store: wrapped,
      humanPrincipal: 'human:alice',
      deviceId: 'dev-a',
      scopeId: 'channel:main',
      activeHumanMembers: 2,
      otherHumanActive: true,
    });
    assert.equal(a2, 'agent');

    // Bob (newcomer on his device/principal) has no stored preference -> defaults to `'people'`.
    const b1 = resolveComposerAudienceDefault({
      store: wrapped,
      humanPrincipal: 'human:bob',
      deviceId: 'dev-b',
      scopeId: 'channel:main',
      activeHumanMembers: 2,
      otherHumanActive: true,
    });
    assert.equal(b1, 'people');
  });

  it('tracks active human context from presence and recent scope messages', () => {
    const ctx = resolveActiveHumanContext({
      selfId: 'human:alice',
      actors: [mkActor('human:alice', { updatedAt: 100_000 })],
      messages: [mkMsg({ author: 'bob', authorKind: 'human', channel: 'design', createdAt: 95_000 })],
      scopeChannel: 'design',
      scopeThreadId: '',
      nowMs: 100_000,
    });
    assert.equal(ctx.activeHumanMembers, 2);
    assert.equal(ctx.otherHumanActive, true);
  });

  it('wrapStateForPeopleAudience fails closed on @agent/@role mentions and stamps audience:people', async () => {
    const actors = [
      mkActor('human:bob', { human: true }),
      mkActor('agent:worker1', { human: false }),
    ];
    let committed: MutateInput | null = null;
    const fakeState = {
      async enqueue(tx: MutateInput) {
        committed = tx;
        return {
          id: 'out-1',
          createdAt: 1,
          status: 'queued',
          tx,
        };
      },
    } as unknown as AnyUiState;

    assert.throws(
      () => wrapStateForPeopleAudience(fakeState, 'ping @worker1', actors),
      /People-only side-chat cannot mention @worker1/,
    );
    assert.throws(
      () => wrapStateForPeopleAudience(fakeState, 'ping @role:lead', actors),
      /People-only side-chat cannot mention @role:lead/,
    );

    const wrapped = wrapStateForPeopleAudience(fakeState, 'hey @bob privately', actors);
    await wrapped.enqueue!({
      ops: [
        {
          PutNode: {
            id: 'msg-p1',
            tags: ['message'],
            body: { author: 'human:alice', channel: 'main', text: 'hey @bob privately', to: ['bob'] },
          },
        },
        {
          PutEdge: { src: 'msg-p1', dst: 'agent:bob', kind: 'mentions' },
        },
        {
          EmitEvent: { kind: 'chat.message', target: 'channel:main', payload: { channel: 'main' } },
        },
      ],
    });

    assert.ok(committed);
    const pn = (committed as MutateInput).ops[0] as { PutNode: { tags: string[]; body: Record<string, unknown> } };
    const pe = (committed as MutateInput).ops[1] as { PutEdge: { dst: string } };
    const ee = (committed as MutateInput).ops[2] as { EmitEvent: { payload: Record<string, unknown> } };
    assert.equal(pn.PutNode.body['audience'], 'people');
    assert.ok(pn.PutNode.tags.includes(TAG_AUDIENCE_PEOPLE));
    assert.deepEqual(pn.PutNode.body['to'], ['human:bob']);
    assert.equal(pe.PutEdge.dst, 'human:bob');
    assert.equal(ee.EmitEvent.payload['audience'], 'people');
  });

  it('renders People only badge & muted styling for audience:people messages', () => {
    const doc = new FakeDoc();
    const ac = new AbortController();
    const msg = mkMsg({
      id: 'msg-side-1',
      tags: ['message', TAG_AUDIENCE_PEOPLE],
      body: 'Private human discussion',
    });
    assert.equal(isPeopleOnlyMessage(msg), true);
    assert.equal(isPeopleOnlyMessage(mkMsg({ tags: ['message'] })), false);

    const hooks = {
      signal: ac.signal,
      getKnowledge: () => [],
    };
    const el = renderStreamRow(
      doc as unknown as Document,
      { message: msg, compact: false, isRoot: true, isAudit: false, dayStart: false },
      hooks,
    ) as unknown as FakeEl;
    assert.equal(el.dataset['audience'], 'people');
    assert.equal(el.dataset['peopleOnly'], 'true');
    const im = el.children.find((c) => c.tagName === 'imp-message');
    assert.ok(im);
    assert.equal(im.authorBadge, PEOPLE_ONLY_BADGE_LABEL);

    const compactEl = renderStreamRow(
      doc as unknown as Document,
      { message: msg, compact: true, isRoot: false, isAudit: false, dayStart: false },
      hooks,
    ) as unknown as FakeEl;
    assert.equal(compactEl.dataset['peopleOnly'], 'true');
    const bodyEl = compactEl.children.find((c) => c.className === 'swarm-msg-body');
    assert.ok(bodyEl);
    assert.ok(
      bodyEl.children.some(
        (c) => c.dataset['part'] === 'audience-badge' && c.textContent === PEOPLE_ONLY_BADGE_LABEL,
      ),
    );
  });

  it('EC1: single-human cold mount and omitted/null/agent sends never import composer_audience.js', async () => {
    const doc = new FakeDoc();
    const host = doc.createElement('section');
    const ac = new AbortController();
    const selfId = signal('owner');
    const actors = signal<readonly NodeRecord[]>([
      mkActor('human:alice', { updatedAt: 10_000 }),
      { ...mkActor('human:bob', { updatedAt: 10_000 }), deleted: true },
      mkActor('agent:worker1', { human: false }),
    ]);
    const messages = signal<readonly GraphMessage[]>([
      mkMsg({ author: 'worker1', authorKind: 'agent' }),
      mkMsg({ id: 'msg-sys', author: 'system', authorKind: 'system' }),
    ]);
    const channel = signal('main');
    const threadId = signal('');
    let loadCalls = 0;
    const resolveSend = bindFeedAudience(
      host as unknown as HTMLElement,
      ac.signal,
      () => ({
        selfId: selfId.value,
        actors: actors.value,
        messages: messages.value,
        channel: channel.value,
        threadId: threadId.value,
        nowMs: 10_500,
      }),
      undefined,
      async () => {
        loadCalls += 1;
        return audienceMod;
      },
    );

    // Generic selfId variants with 1 live human + deleted human + agent/system stay lazy.
    assert.equal(loadCalls, 0);
    selfId.value = 'human:owner';
    assert.equal(loadCalls, 0);
    selfId.value = 'human:alice';
    assert.equal(loadCalls, 0);
    assert.equal(host.children.length, 0);

    const fakeState = { async enqueue(tx: MutateInput) { return { id: 'o', createdAt: 1, status: 'queued', tx }; } } as unknown as AnyUiState;
    for (const raw of [undefined, null, 'agent', ' AGENT ', '']) {
      const wrapped = await resolveSend(fakeState, raw, 'hello', actors.peek());
      assert.equal(wrapped, null);
    }
    assert.equal(loadCalls, 0);
    ac.abort();
  });

  it('EC2: normalizes people/HUMANS/side_chat, honors explicit AGENT override, and falls back on unknown/non-string values', async () => {
    assert.equal(normalizeMessageAudience('people'), 'people');
    assert.equal(normalizeMessageAudience(' HUMANS '), 'people');
    assert.equal(normalizeMessageAudience('side_chat'), 'people');
    assert.equal(normalizeMessageAudience(' AGENT '), 'agent');
    assert.equal(normalizeMessageAudience('bogus'), null);
    assert.equal(normalizeMessageAudience(123), null);

    const doc = new FakeDoc();
    const host = doc.createElement('section');
    const ac = new AbortController();
    const selfId = signal('human:alice');
    const actors = signal<readonly NodeRecord[]>([
      mkActor('human:alice', { updatedAt: 10_000 }),
      mkActor('human:bob', { updatedAt: 10_200 }),
    ]);
    const messages = signal<readonly GraphMessage[]>([]);
    const resolveSend = bindFeedAudience(
      host as unknown as HTMLElement,
      ac.signal,
      () => ({
        selfId: selfId.value,
        actors: actors.value,
        messages: messages.value,
        channel: 'main',
        threadId: '',
        nowMs: 10_500,
      }),
      undefined,
      async () => audienceMod,
    );

    // Wait for lazy mount to settle with 2 active humans -> controller defaults to 'people'.
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(host.children.length, 1);
    assert.equal(host.children[0]!.dataset['audience'], 'people');

    let committed: MutateInput | null = null;
    const fakeState = {
      async enqueue(tx: MutateInput) {
        committed = tx;
        return { id: 'o', createdAt: 1, status: 'queued', tx };
      },
    } as unknown as AnyUiState;

    for (const raw of ['people', ' HUMANS ', 'side_chat']) {
      committed = null;
      const wrapped = await resolveSend(fakeState, raw, 'hey @bob', actors.peek());
      assert.ok(wrapped, `expected wrapped state for ${raw}`);
      await (wrapped as unknown as { enqueue(tx: MutateInput): Promise<unknown> }).enqueue({
        ops: [{ PutNode: { id: 'm-1', tags: ['message'], body: { text: 'hey @bob' } } }],
      });
      const pn = (committed as unknown as MutateInput).ops[0] as { PutNode: { tags: string[]; body: Record<string, unknown> } };
      assert.equal(pn.PutNode.body['audience'], 'people');
      assert.ok(pn.PutNode.tags.includes(TAG_AUDIENCE_PEOPLE));
    }

    // Explicit `' AGENT '` overrides an active `'people'` controller selection.
    assert.equal(await resolveSend(fakeState, ' AGENT ', 'ask @worker1', actors.peek()), null);

    // Unknown / non-string values fall back to active controller ('people'), and to 'agent' once switched.
    assert.ok(await resolveSend(fakeState, 'bogus', 'hey @bob', actors.peek()));
    assert.ok(await resolveSend(fakeState, 123, 'hey @bob', actors.peek()));

    const group = host.children[0]!.children[0]!;
    const agentBtn = group.children.find((b) => b.dataset['audience'] === 'agent')!;
    agentBtn.click();
    assert.equal(host.children[0]!.dataset['audience'], 'agent');
    assert.equal(await resolveSend(fakeState, 'bogus', 'hi', actors.peek()), null);
    assert.equal(await resolveSend(fakeState, 123, 'hi', actors.peek()), null);
    ac.abort();
  });

  it('EC3: multi-human trigger syncs latest state once, honors mid-import abort, and retries cleanly after load failure', async () => {
    // (a) Deferred load + fresh state sync + single mount across multiple reactive updates.
    const doc = new FakeDoc();
    const host = doc.createElement('section');
    const ac = new AbortController();
    const selfId = signal('human:alice');
    const actors = signal<readonly NodeRecord[]>([mkActor('human:alice', { updatedAt: 10_000 })]);
    const messages = signal<readonly GraphMessage[]>([]);
    const channel = signal('main');
    let loadCalls = 0;
    let resolveLoad!: (m: typeof audienceMod) => void;

    bindFeedAudience(
      host as unknown as HTMLElement,
      ac.signal,
      () => ({
        selfId: selfId.value,
        actors: actors.value,
        messages: messages.value,
        channel: channel.value,
        threadId: '',
        nowMs: 10_500,
      }),
      undefined,
      () => {
        loadCalls += 1;
        return new Promise<typeof audienceMod>((res) => { resolveLoad = res; });
      },
    );
    assert.equal(loadCalls, 0);

    // Second distinct human arrives via human-authored message -> starts single lazy load.
    messages.value = [mkMsg({ author: 'bob', authorKind: 'human', channel: 'design', createdAt: 10_200 })];
    assert.equal(loadCalls, 1);
    // Signal updates while import is still in flight reuse the same in-flight promise.
    channel.value = 'design';
    assert.equal(loadCalls, 1);

    resolveLoad(audienceMod);
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(host.children.length, 1);
    assert.equal(host.children[0]!.hidden, false);
    // Latest channel ('design') was synced so bob's recent post in 'design' activates 'people' default.
    assert.equal(host.children[0]!.dataset['audience'], 'people');
    ac.abort();

    // (b) Aborting signal mid-import skips mounting/appending.
    const hostAbort = doc.createElement('section');
    const acAbort = new AbortController();
    let resolveAbortLoad!: (m: typeof audienceMod) => void;
    bindFeedAudience(
      hostAbort as unknown as HTMLElement,
      acAbort.signal,
      () => ({
        selfId: 'human:alice',
        actors: [mkActor('human:alice'), mkActor('bob', { human: true })],
        messages: [],
        channel: 'main',
        threadId: '',
        nowMs: 10_500,
      }),
      undefined,
      () => new Promise<typeof audienceMod>((res) => { resolveAbortLoad = res; }),
    );
    acAbort.abort();
    resolveAbortLoad(audienceMod);
    await Promise.resolve();
    await Promise.resolve();
    assert.equal(hostAbort.children.length, 0);

    // (c) Rejected load emits no unhandled rejection and clears cached promise for retry.
    const hostRetry = doc.createElement('section');
    const acRetry = new AbortController();
    const retryActors = signal<readonly NodeRecord[]>([
      mkActor('human:alice', { updatedAt: 10_000 }),
      mkActor('human:bob', { updatedAt: 10_200 }),
    ]);
    let attempts = 0;
    const unhandled: unknown[] = [];
    const onUnhandled = (err: unknown): void => { unhandled.push(err); };
    process.on('unhandledRejection', onUnhandled);
    try {
      bindFeedAudience(
        hostRetry as unknown as HTMLElement,
        acRetry.signal,
        () => ({
          selfId: 'human:alice',
          actors: retryActors.value,
          messages: [],
          channel: 'main',
          threadId: '',
          nowMs: 10_500,
        }),
        undefined,
        () => {
          attempts += 1;
          if (attempts === 1) return Promise.reject(new Error('transient chunk failure'));
          return Promise.resolve(audienceMod);
        },
      );
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(attempts, 1);
      assert.equal(hostRetry.children.length, 0);
      assert.equal(unhandled.length, 0);

      // Next reactive trigger retries and mounts cleanly.
      retryActors.value = [
        mkActor('human:alice', { updatedAt: 10_100 }),
        mkActor('human:bob', { updatedAt: 10_300 }),
      ];
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(attempts, 2);
      assert.equal(hostRetry.children.length, 1);
      assert.equal(unhandled.length, 0);
    } finally {
      process.off('unhandledRejection', onUnhandled);
      acRetry.abort();
    }
  });

  it('EC4: bus/feed share frozen SWARM_SEND_ARGS_SCHEMA, keep 17-module eager closure, and stay <= 12 KiB gz', () => {
    assert.equal(FEED_SEND_ARGS_SCHEMA, BUS_SEND_ARGS_SCHEMA);
    assert.equal(Object.isFrozen(BUS_SEND_ARGS_SCHEMA), true);
    assert.equal(BUS_SEND_ARGS_SCHEMA.additionalProperties, false);
    const props = BUS_SEND_ARGS_SCHEMA.properties as Record<string, { type?: string; enum?: readonly string[] }>;
    assert.equal(Object.isFrozen(props), true);
    assert.deepEqual(props['audience'], { type: 'string', enum: ['people', 'agent'] });
    assert.equal(Object.isFrozen(props['audience']), true);
    assert.equal(Object.isFrozen(props['audience']?.enum), true);

    const distDir = resolve(SWARM_UI_ROOT, 'dist');
    const stripJs = (src: string): string => src
      .replace(/\/\*[\s\S]*?\*\//g, '')
      .replace(/^\s*\/\/.*$/gm, '')
      .replace(/[ \t]+/g, ' ')
      .replace(/\n\s*\n+/g, '\n')
      .trim();
    for (const f of ['index.js', 'feed.js', 'bus.js', 'outbox.js', 'composer_audience.js']) {
      const raw = readFileSync(resolve(distDir, f), 'utf8');
      const rawGz = gzipSync(Buffer.from(raw, 'utf8'), { level: 9 }).byteLength;
      const strippedGz = gzipSync(Buffer.from(stripJs(raw), 'utf8'), { level: 9 }).byteLength;
      assert.ok(rawGz <= 12 * 1024, `dist/${f} raw-gz ${rawGz} B exceeds 12 KiB`);
      assert.ok(strippedGz <= 12 * 1024, `dist/${f} stripped-gz ${strippedGz} B exceeds 12 KiB`);
    }

    const importRe = /(?:import|export)\s*(?:[^;'"]*?\s+from\s*)?['"](\.\/[^'"]+)['"]/g;
    const seen = new Set<string>();
    const queue = ['index.js'];
    while (queue.length > 0) {
      const cur = queue.shift()!;
      if (seen.has(cur)) continue;
      seen.add(cur);
      const src = readFileSync(resolve(distDir, cur), 'utf8');
      for (const m of src.matchAll(importRe)) {
        if (src.slice(m.index, m.index + 7) === 'import(') continue;
        const rel = m[1]!.slice(2);
        const name = rel.endsWith('.js') ? rel : `${rel}.js`;
        if (!seen.has(name)) queue.push(name);
      }
    }
    assert.equal(seen.has('composer_audience.js'), false, 'composer_audience.js must remain lazy');
    assert.equal(seen.size, 17, `expected 17 eager modules, got ${[...seen].sort().join(', ')}`);
  });

  it('task-762 EC1: global swarm.message.send honors explicit audience with or without mounted feed, passes null previewStore, rejects @agent, and honors explicit agent override', async () => {
    const now = Date.now();
    const transport = createMemoryTransport({ storeId: 'default' });
    await transport.commit({
      storeId: 'default',
      clientOpId: 'seed-762-ec1',
      preconditions: [],
      ops: [
        { PutNode: { id: 'human:alice', tags: ['actor', 'human'], body: { user_name: 'alice', here_at_ms: now } } },
        { PutNode: { id: 'human:bob', tags: ['actor', 'human'], body: { user_name: 'bob', here_at_ms: now } } },
        { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { id: 'lead', role: 'lead', heartbeat_ms: now, meta: { last_turn_done_ms: now - 5_000 } } } },
      ],
    }, new AbortController().signal);

    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 5 });
    const ac = new AbortController();
    const doc = new FakeDoc();
    const dispatcher = createDispatcher();
    const reg = createWidgetRegistry({ dispatcher });
    registerWidgets(reg, {
      state,
      document: doc as unknown as Document,
      signal: ac.signal,
      getViewerUserName: () => 'alice',
      registerCommand: (spec, sig) => dispatcher.registerCommand(null, spec, sig ?? ac.signal),
    });
    const bus = acquireSwarmBus(doc as unknown as Document, ac.signal);
    const preview = acquireActivityPreviewStore(doc as unknown as Document, ac.signal);
    const actorsQ = queryActors(state, ac.signal);
    try {
      for (let i = 0; i < 40 && (state.sync.peek().phase !== 'live' || actorsQ.peek().items.length < 3); i++) {
        await new Promise((r) => setTimeout(r, 5));
      }
      assert.equal(state.sync.peek().phase, 'live');
      assert.equal(actorsQ.peek().items.length, 3);

      // (a) No feed mounted: explicit audience='people' wraps state and passes null previewStore.
      const r1 = await dispatcher.dispatch(
        'swarm.message.send',
        { id: 'ec1-p1', clientOpId: 'op-ec1-p1', body: 'hi @bob privately', audience: 'people' },
        { source: 'omnibox' },
      );
      assert.equal(r1.ok, true, `expected ok, got ${JSON.stringify(r1)}`);
      const n1 = state.node('ec1-p1').peek();
      assert.ok(n1, 'expected ec1-p1 node committed');
      assert.equal(n1.body['audience'], 'people');
      assert.ok(n1.tags.includes(TAG_AUDIENCE_PEOPLE));
      assert.deepEqual(n1.body['to'], ['human:bob']);
      assert.equal(preview.optimisticWakes.peek().length, 0);

      // (b) Explicit audience='people' fails closed on @agent mentions even without a mounted feed.
      const rBad = await dispatcher.dispatch(
        'swarm.message.send',
        { id: 'ec1-p-bad', clientOpId: 'op-ec1-p-bad', body: 'ping @lead', audience: 'people' },
        { source: 'omnibox' },
      );
      assert.equal(rBad.ok, false);
      assert.match(rBad.message ?? '', /People-only side-chat cannot mention @lead/);
      assert.equal(state.node('ec1-p-bad').peek(), undefined);
      assert.equal(preview.optimisticWakes.peek().length, 0);

      // (c) Direct helper accepts ' HUMANS ' and 'side_chat' with no mounted feed.
      for (const alias of [' HUMANS ', 'side_chat']) {
        let committed: MutateInput | null = null;
        const fakeState = {
          async enqueue(tx: MutateInput) { committed = tx; return { id: 'o', createdAt: 1, status: 'queued', tx }; },
        } as unknown as AnyUiState;
        const p = resolveSwarmAudienceSend(null, fakeState, alias, 'hey @bob', actorsQ.peek().items);
        assert.ok(p && typeof (p as Promise<unknown>).then === 'function', `expected Promise for ${alias}`);
        const wrapped = await p;
        assert.ok(wrapped);
        await (wrapped as unknown as { enqueue(tx: MutateInput): Promise<unknown> }).enqueue({
          ops: [{ PutNode: { id: 'm-alias', tags: ['message'], body: { text: 'hey @bob' } } }],
        });
        const pn = (committed as unknown as MutateInput).ops[0] as { PutNode: { tags: string[]; body: Record<string, unknown> } };
        assert.equal(pn.PutNode.body['audience'], 'people');
        assert.ok(pn.PutNode.tags.includes(TAG_AUDIENCE_PEOPLE));
      }

      // (d) Mount feed with active 'people' toggle; explicit 'agent'/' AGENT ' overrides and returns sync null.
      const host = doc.createElement('section');
      const feedAc = new AbortController();
      bindFeedAudience(
        host as unknown as HTMLElement,
        feedAc.signal,
        () => ({
          selfId: 'human:alice',
          actors: actorsQ.peek().items,
          messages: [],
          channel: 'main',
          threadId: '',
          nowMs: now,
        }),
        undefined,
        async () => audienceMod,
        bus,
      );
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(host.children[0]?.dataset['audience'], 'people');

      assert.equal(resolveSwarmAudienceSend(bus, state, 'agent', 'ping @lead', actorsQ.peek().items, { channel: 'main', threadId: '' }), null);
      assert.equal(resolveSwarmAudienceSend(bus, state, ' AGENT ', 'ping @lead', actorsQ.peek().items, { channel: 'main', threadId: '' }), null);

      const rAgent = await dispatcher.dispatch(
        'swarm.message.send',
        { id: 'ec1-a1', clientOpId: 'op-ec1-a1', body: 'ping @lead', audience: 'agent' },
        { source: 'omnibox' },
      );
      assert.equal(rAgent.ok, true);
      const nAgent = state.node('ec1-a1').peek();
      assert.ok(nAgent);
      assert.equal(nAgent.body['audience'], undefined);
      assert.equal(nAgent.tags.includes(TAG_AUDIENCE_PEOPLE), false);

      // (e) Switch controller to 'agent'; explicit audience='people' still wraps and suppresses previewStore.
      const group = host.children[0]!.children[0]!;
      group.children.find((b) => b.dataset['audience'] === 'agent')!.click();
      assert.equal(host.children[0]!.dataset['audience'], 'agent');
      const wakesBefore = preview.optimisticWakes.peek().length;
      const rP2 = await dispatcher.dispatch(
        'swarm.message.send',
        { id: 'ec1-p2', clientOpId: 'op-ec1-p2', body: 'still private @bob', audience: 'people' },
        { source: 'omnibox' },
      );
      assert.equal(rP2.ok, true);
      const nP2 = state.node('ec1-p2').peek();
      assert.ok(nP2);
      assert.equal(nP2.body['audience'], 'people');
      assert.ok(nP2.tags.includes(TAG_AUDIENCE_PEOPLE));
      assert.equal(preview.optimisticWakes.peek().length, wakesBefore);
      feedAc.abort();
    } finally {
      ac.abort();
      await state.dispose();
    }
  });

  it('task-762 EC2: global swarm.message.send scope-matches active People toggle and never leaks across channels, threads, branches, or buses', async () => {
    const now = Date.now();
    const transport = createMemoryTransport({ storeId: 'default' });
    await transport.commit({
      storeId: 'default',
      clientOpId: 'seed-762-ec2',
      preconditions: [],
      ops: [
        { PutNode: { id: 'human:alice', tags: ['actor', 'human'], body: { user_name: 'alice', here_at_ms: now } } },
        { PutNode: { id: 'human:bob', tags: ['actor', 'human'], body: { user_name: 'bob', here_at_ms: now } } },
        { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { id: 'lead', role: 'lead', heartbeat_ms: now } } },
        { PutNode: { id: 'channel:design', tags: ['channel', 'user_channel'], body: { name: 'design', label: 'Design', source: 'user' } } },
        { PutNode: { id: 'root-main', tags: ['message'], body: { body: 'root', author: 'human:alice', created_at: now - 3_000 } } },
        { PutNode: { id: 'reply-main', tags: ['message'], body: { body: 'reply', author: 'human:bob', reply_to: 'root-main', thread_id: 'root-main', created_at: now - 2_000 } } },
        { PutNode: { id: 'root-other', tags: ['message'], body: { body: 'other root', author: 'human:alice', created_at: now - 1_500 } } },
        { PutNode: { id: 'branch-sq', tags: ['branch'], body: { body: 'side q', author: 'human:alice', parent_id: 'root-main', side_question: true, created_at: now - 1_000 } } },
      ],
    }, new AbortController().signal);

    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 5 });
    const ac = new AbortController();
    const docA = new FakeDoc();
    const docB = new FakeDoc();
    const dispA = createDispatcher();
    const dispB = createDispatcher();
    registerWidgets(createWidgetRegistry({ dispatcher: dispA }), {
      state,
      document: docA as unknown as Document,
      signal: ac.signal,
      getViewerUserName: () => 'alice',
      registerCommand: (spec, sig) => dispA.registerCommand(null, spec, sig ?? ac.signal),
    });
    registerWidgets(createWidgetRegistry({ dispatcher: dispB }), {
      state,
      document: docB as unknown as Document,
      signal: ac.signal,
      getViewerUserName: () => 'alice',
      registerCommand: (spec, sig) => dispB.registerCommand(null, spec, sig ?? ac.signal),
    });
    const busA = acquireSwarmBus(docA as unknown as Document, ac.signal);
    const previewA = acquireActivityPreviewStore(docA as unknown as Document, ac.signal);
    const actorsQ = queryActors(state, ac.signal);
    const chQ = queryNodes(state, undefined, ac.signal, ['plugin_channel', 'user_channel']);
    const msgQ = queryNodes(state, undefined, ac.signal, ['message', 'branch']);
    try {
      for (let i = 0; i < 40 && (state.sync.peek().phase !== 'live' || actorsQ.peek().items.length < 3 || chQ.peek().items.length < 1 || msgQ.peek().items.length < 4); i++) {
        await new Promise((r) => setTimeout(r, 5));
      }
      const feedCh = signal('main');
      const feedTid = signal('');
      const hostA = docA.createElement('section');
      const feedAc = new AbortController();
      bindFeedAudience(
        hostA as unknown as HTMLElement,
        feedAc.signal,
        () => ({
          selfId: 'human:alice',
          actors: actorsQ.peek().items,
          messages: [],
          channel: feedCh.value,
          threadId: feedTid.value,
          nowMs: now,
        }),
        undefined,
        async () => audienceMod,
        busA,
      );
      await Promise.resolve();
      await Promise.resolve();
      assert.equal(hostA.children[0]?.dataset['audience'], 'people');

      // (a) Matching (busA, 'main', '') wraps omitted-audience omnibox send and suppresses previewStore.
      const rMatch = await dispA.dispatch('swarm.message.send', { id: 'ec2-match', body: 'hey @bob' }, { source: 'omnibox' });
      assert.equal(rMatch.ok, true);
      assert.equal(state.node('ec2-match').peek()?.body['audience'], 'people');
      assert.ok(state.node('ec2-match').peek()?.tags.includes(TAG_AUDIENCE_PEOPLE));
      assert.equal(previewA.optimisticWakes.peek().length, 0);

      // (b) Different channel ('design') does NOT inherit 'people'.
      const rDiffCh = await dispA.dispatch('swarm.message.send', { id: 'ec2-diff-ch', body: 'design msg', channel: 'design' }, { source: 'omnibox' });
      assert.equal(rDiffCh.ok, true);
      assert.equal(state.node('ec2-diff-ch').peek()?.body['audience'], undefined);
      assert.equal(state.node('ec2-diff-ch').peek()?.tags.includes(TAG_AUDIENCE_PEOPLE), false);

      // (c) Different thread (replyTo='root-main' while feed is on root '') does NOT inherit 'people'.
      const rDiffTid = await dispA.dispatch('swarm.message.send', { id: 'ec2-diff-tid', body: 'thread reply', replyTo: 'root-main' }, { source: 'omnibox' });
      assert.equal(rDiffTid.ok, true);
      assert.equal(state.node('ec2-diff-tid').peek()?.body['audience'], undefined);
      assert.equal(state.node('ec2-diff-tid').peek()?.tags.includes(TAG_AUDIENCE_PEOPLE), false);

      // (d) Different bus (dispB / busB) does NOT inherit busA's 'people' toggle.
      const rDiffBus = await dispB.dispatch('swarm.message.send', { id: 'ec2-diff-bus', body: 'other bus' }, { source: 'omnibox' });
      assert.equal(rDiffBus.ok, true);
      assert.equal(state.node('ec2-diff-bus').peek()?.body['audience'], undefined);
      assert.equal(state.node('ec2-diff-bus').peek()?.tags.includes(TAG_AUDIENCE_PEOPLE), false);

      // (e) Switch feedA to thread 'root-main': nested reply to 'reply-main' wraps, while root send & other thread do not.
      feedTid.value = 'root-main';
      assert.equal(hostA.children[0]?.dataset['audience'], 'people');
      const rNested = await dispA.dispatch('swarm.message.send', { id: 'ec2-nested', body: 'nested @bob', replyTo: 'reply-main' }, { source: 'omnibox' });
      assert.equal(rNested.ok, true);
      assert.equal(state.node('ec2-nested').peek()?.body['audience'], 'people');
      assert.ok(state.node('ec2-nested').peek()?.tags.includes(TAG_AUDIENCE_PEOPLE));

      const rOtherThread = await dispA.dispatch('swarm.message.send', { id: 'ec2-other-t', body: 'other thread', replyTo: 'root-other' }, { source: 'omnibox' });
      assert.equal(rOtherThread.ok, true);
      assert.equal(state.node('ec2-other-t').peek()?.tags.includes(TAG_AUDIENCE_PEOPLE), false);

      const rRootWhileThread = await dispA.dispatch('swarm.message.send', { id: 'ec2-root-while-t', body: 'root msg' }, { source: 'omnibox' });
      assert.equal(rRootWhileThread.ok, true);
      assert.equal(state.node('ec2-root-while-t').peek()?.tags.includes(TAG_AUDIENCE_PEOPLE), false);

      // (f) Branch side-question never inherits 'people' even if feed threadId points to the branch id.
      feedTid.value = 'branch-sq';
      assert.equal(hostA.children[0]?.dataset['audience'], 'people');
      const rBranch = await dispA.dispatch('swarm.message.send', { id: 'ec2-branch', body: 'branch follow-up', replyTo: 'branch-sq' }, { source: 'omnibox' });
      assert.equal(rBranch.ok, true);
      assert.equal(state.node('ec2-branch').peek()?.body['audience'], undefined);
      assert.equal(state.node('ec2-branch').peek()?.tags.includes(TAG_AUDIENCE_PEOPLE), false);

      // (g) Unknown/null audience falls back to scope-matched toggle only.
      feedTid.value = '';
      assert.ok(await resolveSwarmAudienceSend(busA, state, null, 'hey @bob', actorsQ.peek().items, { channel: 'main', threadId: '' }));
      assert.ok(await resolveSwarmAudienceSend(busA, state, 'bogus', 'hey @bob', actorsQ.peek().items, { channel: 'main', threadId: '' }));
      assert.equal(resolveSwarmAudienceSend(busA, state, 'bogus', 'hey @bob', actorsQ.peek().items, { channel: 'design', threadId: '' }), null);
      assert.equal(resolveSwarmAudienceSend(busA, state, null, 'hey @bob', actorsQ.peek().items, { channel: 'main', threadId: '', isBranch: true }), null);

      feedAc.abort();
    } finally {
      ac.abort();
      await state.dispose();
    }
  });

  it('task-762 EC3: synchronous 0-microtask default send and fail-closed retryable load failure on explicit people send', async () => {
    const doc = new FakeDoc();
    const host = doc.createElement('section');
    const ac = new AbortController();
    const fakeState = { async enqueue(tx: MutateInput) { return { id: 'o', createdAt: 1, status: 'queued', tx }; } } as unknown as AnyUiState;
    const singleActors = [mkActor('human:alice')];
    let loadCalls = 0;
    const resolveSend = bindFeedAudience(
      host as unknown as HTMLElement,
      ac.signal,
      () => ({ selfId: 'human:alice', actors: singleActors, messages: [], channel: 'main', threadId: '', nowMs: 10_000 }),
      undefined,
      async () => { loadCalls += 1; return audienceMod; },
    );

    // (a) Resolver returns strict synchronous null (not a Promise) on default/agent/unknown when no active 'people' toggle.
    for (const raw of [undefined, null, '', 'agent', ' AGENT ', 'bogus', 123]) {
      const ret = resolveSend(fakeState, raw, 'hello', singleActors);
      assert.equal(ret, null, `expected synchronous null for ${String(raw)}`);
      const gRet = resolveSwarmAudienceSend(null, fakeState, raw, 'hello', singleActors, { channel: 'main', threadId: '' }, async () => {
        loadCalls += 1;
        return audienceMod;
      });
      assert.equal(gRet, null, `expected synchronous global null for ${String(raw)}`);
    }
    assert.equal(loadCalls, 0);
    ac.abort();

    // (b) Global swarm.message.send default send invokes submitSwarmSend synchronously (0 microtasks before pendingSends + optimisticWakes).
    const now = Date.now();
    const transport = createMemoryTransport({ storeId: 'default' });
    await transport.commit({
      storeId: 'default',
      clientOpId: 'seed-762-ec3',
      preconditions: [],
      ops: [
        { PutNode: { id: 'agent:lead', tags: ['actor', 'agent', 'role:lead'], body: { id: 'lead', role: 'lead', heartbeat_ms: now, meta: { last_turn_done_ms: now - 5_000 } } } },
      ],
    }, new AbortController().signal);
    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 5 });
    const regAc = new AbortController();
    const sendDoc = new FakeDoc();
    const dispatcher = createDispatcher();
    registerWidgets(createWidgetRegistry({ dispatcher }), {
      state,
      document: sendDoc as unknown as Document,
      signal: regAc.signal,
      getViewerUserName: () => 'alice',
      registerCommand: (spec, sig) => dispatcher.registerCommand(null, spec, sig ?? regAc.signal),
    });
    const sendBus = acquireSwarmBus(sendDoc as unknown as Document, regAc.signal);
    const preview = acquireActivityPreviewStore(sendDoc as unknown as Document, regAc.signal);
    const actorsQ = queryActors(state, regAc.signal);
    try {
      for (let i = 0; i < 40 && (state.sync.peek().phase !== 'live' || actorsQ.peek().items.length < 1); i++) {
        await new Promise((r) => setTimeout(r, 5));
      }
      const sendP = dispatcher.dispatch(
        'swarm.message.send',
        { id: 'ec3-sync-1', clientOpId: 'op-ec3-sync-1', body: 'ping @lead' },
        { source: 'omnibox' },
      );
      // Assert synchronously BEFORE any await or microtask!
      assert.equal(sendBus.pendingSends.peek().some((p) => p.entry.clientOpId === 'op-ec3-sync-1'), true);
      assert.equal(preview.optimisticWakes.peek().some((w) => w.messageId === 'ec3-sync-1'), true);
      const res = await sendP;
      assert.equal(res.ok, true);
    } finally {
      regAc.abort();
      await state.dispose();
    }

    // (c) Explicit 'people' send fails closed when lazy import rejects, and clears cached promise for retry.
    let attempts = 0;
    const flakyLoad = () => {
      attempts += 1;
      if (attempts === 1) return Promise.reject(new Error('chunk load 503'));
      return Promise.resolve(audienceMod);
    };
    const twoActors = [mkActor('human:alice'), mkActor('human:bob')];
    const failP = resolveSwarmAudienceSend(null, fakeState, 'people', 'hey @bob', twoActors, { channel: 'main', threadId: '' }, flakyLoad);
    assert.ok(failP);
    await assert.rejects(failP, /chunk load 503/);
    assert.equal(attempts, 1);

    const retryP = resolveSwarmAudienceSend(null, fakeState, 'people', 'hey @bob', twoActors, { channel: 'main', threadId: '' }, flakyLoad);
    assert.ok(retryP);
    const wrapped = await retryP;
    assert.ok(wrapped);
    assert.equal(attempts, 2);
  });

  it('task-762 EC4: abort/unmount cleanup & remount ordering on shared bus', async () => {
    const doc = new FakeDoc();
    const bus = {};
    const fakeState = { async enqueue(tx: MutateInput) { return { id: 'o', createdAt: 1, status: 'queued', tx }; } } as unknown as AnyUiState;
    const actors = [
      mkActor('human:alice', { updatedAt: 10_000 }),
      mkActor('human:bob', { updatedAt: 10_200 }),
    ];

    // (a) Mount feed A -> active on bus; aborting feed A removes registration.
    const acA1 = new AbortController();
    bindFeedAudience(
      doc.createElement('section') as unknown as HTMLElement,
      acA1.signal,
      () => ({ selfId: 'human:alice', actors, messages: [], channel: 'main', threadId: '', nowMs: 10_500 }),
      undefined,
      async () => audienceMod,
      bus,
    );
    await Promise.resolve();
    await Promise.resolve();
    assert.ok(await resolveSwarmAudienceSend(bus, fakeState, undefined, 'hi @bob', actors, { channel: 'main', threadId: '' }));

    acA1.abort();
    assert.equal(resolveSwarmAudienceSend(bus, fakeState, undefined, 'hi @bob', actors, { channel: 'main', threadId: '' }), null);

    // (b) Remount ordering: feed B mounts on same bus BEFORE old feed A aborts; aborting A preserves B.
    const acOld = new AbortController();
    const acNew = new AbortController();
    bindFeedAudience(
      doc.createElement('section') as unknown as HTMLElement,
      acOld.signal,
      () => ({ selfId: 'human:alice', actors, messages: [], channel: 'main', threadId: '', nowMs: 10_500 }),
      undefined,
      async () => audienceMod,
      bus,
    );
    await Promise.resolve();
    await Promise.resolve();

    bindFeedAudience(
      doc.createElement('section') as unknown as HTMLElement,
      acNew.signal,
      () => ({ selfId: 'human:alice', actors, messages: [], channel: 'design', threadId: '', nowMs: 10_500 }),
      undefined,
      async () => audienceMod,
      bus,
    );
    await Promise.resolve();
    await Promise.resolve();

    // New binding (design) is active immediately; old scope (main) is superseded.
    assert.equal(resolveSwarmAudienceSend(bus, fakeState, undefined, 'hi @bob', actors, { channel: 'main', threadId: '' }), null);
    assert.ok(await resolveSwarmAudienceSend(bus, fakeState, undefined, 'hi @bob', actors, { channel: 'design', threadId: '' }));

    // Aborting old feed must NOT delete the newer replacement binding.
    acOld.abort();
    assert.ok(await resolveSwarmAudienceSend(bus, fakeState, undefined, 'hi @bob', actors, { channel: 'design', threadId: '' }));

    // Aborting new feed cleans up the bus map.
    acNew.abort();
    assert.equal(resolveSwarmAudienceSend(bus, fakeState, undefined, 'hi @bob', actors, { channel: 'design', threadId: '' }), null);
  });

  it('task-7187: swarm.message.send accepts omnibox spaceArgs (storeId, storeUid, attachment.storeId) on thread reply and still rejects unknown args', async () => {
    const now = Date.now();
    const transport = createMemoryTransport({ storeId: 'default' });
    await transport.commit({
      storeId: 'default',
      clientOpId: 'seed-7187',
      preconditions: [],
      ops: [
        { PutNode: { id: 'human:alice', tags: ['actor', 'human'], body: { user_name: 'alice', here_at_ms: now } } },
        { PutNode: { id: 'msg-root-7187', tags: ['message', 'channel:main'], body: { author: 'alice', text: 'root post', seq: 1, created_at: now - 1_000 } } },
      ],
    }, new AbortController().signal);

    const state = createState({ transport, storeId: 'default', storage: null, channelFactory: null, url: null, retryBaseMs: 5 });
    const ac = new AbortController();
    const doc = new FakeDoc();
    const dispatcher = createDispatcher();
    const reg = createWidgetRegistry({ dispatcher });
    registerWidgets(reg, {
      state,
      document: doc as unknown as Document,
      signal: ac.signal,
      getViewerUserName: () => 'alice',
      registerCommand: (spec, sig) => dispatcher.registerCommand(null, spec, sig ?? ac.signal),
    });
    try {
      for (let i = 0; i < 40 && state.sync.peek().phase !== 'live'; i++) {
        await new Promise((r) => setTimeout(r, 5));
      }

      const personalReply = await dispatcher.dispatch(
        'swarm.message.send',
        {
          body: 'Remove the loc limits',
          replyTo: 'msg-root-7187',
          sourceView: 'chat',
          storeId: 'default',
          storeUid: 'uid-personal',
        },
        { source: 'omnibox', manifest: { capabilities: ['state.write'], writes: ['*'] } },
      );
      assert.equal(personalReply.ok, true, `expected personal thread reply with storeId/storeUid to pass schema: ${JSON.stringify(personalReply)}`);

      const sharedWithAtt = await dispatcher.dispatch(
        'swarm.message.send',
        {
          body: 'Shared thread reply with attachment',
          replyTo: 'msg-root-7187',
          sourceView: 'chat',
          storeId: 'team-eng',
          storeUid: 'uid-eng',
          attachments: [{ blobId: 'a'.repeat(64), name: 'note.txt', mime: 'text/plain', size: 12, storeId: 'team-eng' }],
        },
        { source: 'omnibox', manifest: { capabilities: ['state.write'], writes: ['*'] } },
      );
      assert.equal(sharedWithAtt.ok, true, `expected shared thread reply with storeId/storeUid/attachment.storeId to pass schema: ${JSON.stringify(sharedWithAtt)}`);

      const badUnknown = await dispatcher.dispatch(
        'swarm.message.send',
        { body: 'Should reject unknown', bogusField: 'nope' },
        { source: 'omnibox', manifest: { capabilities: ['state.write'], writes: ['*'] } },
      );
      assert.equal(badUnknown.ok, false);
      assert.equal((badUnknown as { code: string }).code, 'E_INVALID_ARGS');
      assert.equal((badUnknown as { message: string }).message, '$.bogusField: unexpected');
    } finally {
      ac.abort();
      state.dispose();
    }
  });
});
