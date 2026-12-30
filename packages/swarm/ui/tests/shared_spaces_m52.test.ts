// Multi-User M5.2: Shared Spaces Across Plugins (`swarm`, `tasks`, `views`, `diff`, `flywheel`)
// Verifies multi-space discovery, fan-out merging, Personal-vs-Shared sorting, Drive-style `👥 <space>` badges,
// write routing to origin `storeId`, active space filtering, offline fallback + degraded bar, and 401/403 revocation.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(HERE, '../../../..');
const UI_ROOT = resolve(REPO_ROOT, 'clients', 'web');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier.startsWith('@imp/core/')) {
      const raw = specifier.slice('@imp/core/'.length);
      const sub = raw.endsWith('.js') ? raw.replace(/\.js$/, '.ts') : (extname(raw) ? raw : `${raw}.ts`);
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
      const raw = specifier.slice('@imp/components/'.length);
      const sub = raw.endsWith('.js') ? raw.replace(/\.js$/, '.ts') : (extname(raw) ? raw : `${raw}.ts`);
      return nextResolve(pathToFileURL(resolve(UI_ROOT, 'components', sub)).href, context);
    }
    if (specifier.startsWith('.') && context.parentURL?.startsWith('file:')) {
      const baseDir = dirname(fileURLToPath(context.parentURL));
      if (specifier.endsWith('.js')) {
        const tsCandidate = resolve(baseDir, specifier.replace(/\.js$/, '.ts'));
        if (existsSync(tsCandidate)) return nextResolve(pathToFileURL(tsCandidate).href, context);
      } else if (!extname(specifier)) {
        const tsCandidate = resolve(baseDir, `${specifier}.ts`);
        if (existsSync(tsCandidate)) return nextResolve(pathToFileURL(tsCandidate).href, context);
      }
    }
    return nextResolve(specifier, context);
  },
});

const g = globalThis as Record<string, unknown>;
if (!g['HTMLElement']) g['HTMLElement'] = class {};
if (!g['customElements']) g['customElements'] = { get: () => undefined, define: () => {} };

import type { NodeRecord } from '../../../../clients/web/core/state.ts';
import type { ClassifiedAgent } from '../graph.ts';

function makeMiniDom() {
  const attrsMap = new WeakMap<object, Map<string, string>>();
  const ensureAttrs = (o: object): Map<string, string> => {
    let m = attrsMap.get(o);
    if (!m) { m = new Map(); attrsMap.set(o, m); }
    return m;
  };
  const mkNode = (tagName: string): HTMLElement => {
    const children: HTMLElement[] = [];
    const dataset: Record<string, string> = {};
    const node: Record<string, unknown> = {
      tagName: tagName.toUpperCase(),
      children,
      className: '',
      textContent: '',
      title: '',
      dataset,
      style: {},
      setAttribute(k: string, v: string) { ensureAttrs(node).set(k, String(v)); },
      getAttribute(k: string) { return ensureAttrs(node).get(k) ?? null; },
      addEventListener() {},
      append(...els: Array<HTMLElement | string>) {
        for (const el of els) {
          if (typeof el === 'string') node.textContent = String(node.textContent ?? '') + el;
          else { (el as Record<string, unknown>).parentElement = node; children.push(el); }
        }
      },
      appendChild(el: HTMLElement) { (el as Record<string, unknown>).parentElement = node; children.push(el); return el; },
      get firstChild() { return children[0] ?? null; },
      insertBefore(el: HTMLElement, ref: HTMLElement | null) {
        (el as Record<string, unknown>).parentElement = node;
        const idx = ref ? children.indexOf(ref) : -1;
        if (idx >= 0) children.splice(idx, 0, el);
        else children.push(el);
        return el;
      },
      prepend(...els: HTMLElement[]) {
        for (let i = els.length - 1; i >= 0; i--) {
          const el = els[i]!;
          (el as Record<string, unknown>).parentElement = node;
          children.unshift(el);
        }
      },
      replaceWith(el: HTMLElement) {
        const parent = node.parentElement as { children?: HTMLElement[] } | undefined;
        if (!parent?.children) return;
        const idx = parent.children.indexOf(node as unknown as HTMLElement);
        if (idx >= 0) { (el as Record<string, unknown>).parentElement = parent; parent.children.splice(idx, 1, el); }
      },
      remove() {
        const parent = node.parentElement as { children?: HTMLElement[] } | undefined;
        if (!parent?.children) return;
        const idx = parent.children.indexOf(node as unknown as HTMLElement);
        if (idx >= 0) parent.children.splice(idx, 1);
      },
      querySelector(sel: string): HTMLElement | null {
        const cleanSel = sel.replace(/^:scope(?:\s*>\s*|\s+)/, '');
        const attrM = /^\[([a-zA-Z0-9_-]+)(?:="([^"]*)")?\]$/.exec(cleanSel);
        const clsM = /^\.([a-zA-Z0-9_-]+)$/.exec(cleanSel);
        const walk = (arr: HTMLElement[]): HTMLElement | null => {
          for (const c of arr) {
            const cr = c as unknown as Record<string, unknown>;
            if (attrM) {
              const key = attrM[1]!;
              const want = attrM[2];
              const dsKey = key.startsWith('data-') ? key.slice(5).replace(/-([a-z])/g, (_, ch: string) => ch.toUpperCase()) : '';
              const actual = dsKey ? (cr.dataset as Record<string, string>)[dsKey] : (c.getAttribute(key) ?? undefined);
              if (actual !== undefined && (want === undefined || actual === want)) return c;
            } else if (clsM && String(cr.className ?? '').split(/\s+/).includes(clsM[1]!)) {
              return c;
            } else if (String(cr.tagName ?? '').toLowerCase() === cleanSel.toLowerCase()) {
              return c;
            }
            const hit = walk((cr.children as HTMLElement[]) ?? []);
            if (hit) return hit;
          }
          return null;
        };
        return walk(children);
      },
      querySelectorAll(sel: string): HTMLElement[] {
        const hit = (node.querySelector as (s: string) => HTMLElement | null)(sel);
        return hit ? [hit] : [];
      },
    };
    return node as unknown as HTMLElement;
  };
  return {
    createElement: (tag: string) => mkNode(tag),
    querySelector: () => null,
  } as unknown as Document;
}

describe('Multi-User M5.2 — Shared Spaces Across Plugins', () => {
  it('packages/swarm/ui: discovers spaces, fans out nodes/channels, sorts Personal before Shared, routes writes & renders badges/degraded bar', async () => {
    const ms = await import('../multi_space.ts');
    const doc = makeMiniDom();
    const stateSpaces = [
      { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live', storeUid: 'uid-p' },
      { id: 'team-alpha', displayName: 'Team Alpha', isShared: true, isPrimary: false, health: 'live', storeUid: 'uid-a' },
      { id: 'team-off', displayName: 'Team Offline', isShared: true, isPrimary: false, health: 'offline', error: 'unreachable' },
      { id: 'team-revoked', displayName: 'Team Revoked', isShared: true, isPrimary: false, health: 'revoked', error: 'HTTP 403' },
    ];
    const spaces = await ms.discoverMultiSpaces({ stateSpaces });
    assert.equal(spaces.length, 4);
    assert.equal(spaces[0]!.isShared, false);
    assert.equal(spaces[1]!.isShared, true);

    const revoked: string[] = [];
    const cached = new Map<string, readonly NodeRecord[]>([
      ['team-off', [
        { id: 'msg-cached', kind: 'message', body: { text: 'cached msg', channel: 'general' }, tags: ['message'], seq: 1, updated_at: 100 } as unknown as NodeRecord,
      ]],
    ]);
    const fakeClient = {
      baseUrl: 'http://127.0.0.1:7700',
      fetch: async (url: string) => {
        if (url.includes('/stores/personal/') && url.endsWith('/read')) {
          return new Response(JSON.stringify({
            result: {
              Snapshot: {
                results: [
                  { Nodes: [{ id: 'msg-p1', owner: 'alice', tags: ['message'], body: { text: 'hi personal', channel: 'general' }, version: 1, updated_at: 200 }] },
                  { Nodes: [{ id: 'ch:general', owner: 'alice', tags: ['channel'], body: { channel_id: 'general', description: 'Personal main' }, version: 1, updated_at: 150 }] },
                  { Nodes: [] },
                ],
              },
            },
          }), { status: 200 });
        }
        if (url.includes('/stores/team-alpha/') && url.endsWith('/read')) {
          return new Response(JSON.stringify({
            result: {
              Snapshot: {
                results: [
                  { Nodes: [{ id: 'msg-a1', owner: 'alice', tags: ['message'], body: { text: 'hi team', channel: 'ops' }, version: 1, updated_at: 500 }] },
                  { Nodes: [{ id: 'ch:ops', owner: 'alice', tags: ['channel'], body: { channel_id: 'ops', description: 'Team ops' }, version: 1, updated_at: 400 }] },
                  { Nodes: [] },
                ],
              },
            },
          }), { status: 200 });
        }
        return new Response('{}', { status: 404 });
      },
    };

    const snap = await ms.fetchMultiSpaceSwarmData({
      client: fakeClient,
      spaces,
      cachedByStore: cached,
      onRevokeStore: (id) => revoked.push(id),
    });
    assert.deepEqual(revoked, ['team-revoked']);
    assert.equal(snap.degradedStores.length, 2);
    assert.ok(snap.nodes.some((n) => n.id === 'msg-p1' && n.storeId === 'personal' && !n.isShared));
    assert.ok(snap.nodes.some((n) => n.id === 'msg-a1' && n.storeId === 'team-alpha' && n.isShared));
    assert.ok(snap.nodes.some((n) => n.id === 'msg-cached' && n.storeId === 'team-off' && n.cached));

    // Channels sort Personal first, then Shared; same-name channels across spaces keep disjoint scoped keys.
    const sortedCh = ms.buildMultiSpaceChannelList(snap.channels);
    assert.equal(sortedCh.filter((c) => c.rawChannelId === 'main').length, 3);
    assert.notEqual(ms.formatScopedChannelKey('personal', 'main'), ms.formatScopedChannelKey('team-alpha', 'main'));
    const firstSharedIdx = sortedCh.findIndex((c) => c.isShared);
    const lastPersonalIdx = sortedCh.map((c) => c.isShared).lastIndexOf(false);
    assert.ok(lastPersonalIdx >= 0 && firstSharedIdx > lastPersonalIdx);

    // Reply routing preserves origin storeId; new root posts follow active filter or primary.
    const replyRoute = ms.buildMultiSpaceReplyTarget({ itemStoreId: 'team-alpha', activeSpaceId: '', spaces, channel: 'team-alpha/ops' });
    assert.equal(replyRoute.storeId, 'team-alpha');
    assert.equal(replyRoute.channel, 'ops');
    const newRootDefault = ms.buildMultiSpaceReplyTarget({ activeSpaceId: '', spaces, channel: 'general' });
    assert.equal(newRootDefault.storeId, 'personal');

    // Badges: shared gets `👥 Team Alpha`, filtered gets compact `👥`, personal gets none.
    const rowShared = doc.createElement('article');
    ms.attachSpaceBadgeToRow(doc, rowShared, { storeId: 'team-alpha', storeLabel: 'Team Alpha', isShared: true });
    assert.equal(rowShared.querySelector('[data-space-badge="true"]')?.textContent, '👥 Team Alpha');
    ms.attachSpaceBadgeToRow(doc, rowShared, { storeId: 'team-alpha', storeLabel: 'Team Alpha', isShared: true, activeSpaceId: 'team-alpha' });
    assert.equal(rowShared.querySelector('[data-space-badge="true"]')?.textContent, '👥');
    const rowPersonal = doc.createElement('article');
    ms.attachSpaceBadgeToRow(doc, rowPersonal, { storeId: 'personal', storeLabel: 'Personal', isShared: false });
    assert.equal(rowPersonal.querySelector('[data-space-badge="true"]'), null);

    // Degraded bar renders offline + revoked notice.
    const bar = ms.renderDegradedSpacesBar(doc, snap.degradedStores);
    assert.ok(bar?.textContent?.includes('Team Offline offline'));
    assert.ok(bar?.textContent?.includes('access revoked'));

    // Agents multi-space projection & filtering (`@<me>--*` in All spaces, full roster in `?store=<alias>`).
    const pActor = { id: 'actor:worker1', owner: 'alice', tags: ['actor'], body: { name: 'worker1', role: 'worker' }, version: 1, updated_at: 100, storeId: 'personal', storeLabel: 'Personal', isShared: false } as never;
    const sOwnedActor = { id: 'actor:alice--lead', owner: 'alice', tags: ['actor'], body: { name: 'alice--lead', role: 'lead' }, version: 1, updated_at: 200, storeId: 'team-alpha', storeLabel: 'Team Alpha', isShared: true } as never;
    const sOtherActor = { id: 'actor:bob--worker', owner: 'bob', tags: ['actor'], body: { name: 'bob--worker', role: 'worker' }, version: 1, updated_at: 250, storeId: 'team-alpha', storeLabel: 'Team Alpha', isShared: true } as never;
    const allAgents = ms.projectMultiSpaceAgents({
      actors: [pActor, sOwnedActor, sOtherActor],
      spaces,
      activeSpaceId: '',
      viewerId: 'alice',
    });
    assert.equal(allAgents.visibleActors.length, 2);
    assert.ok(allAgents.summaryPills.some((p) => p.storeId === 'team-alpha' && p.agentCount === 2));
    const filteredAgents = ms.projectMultiSpaceAgents({
      actors: [pActor, sOwnedActor, sOtherActor],
      spaces,
      activeSpaceId: 'team-alpha',
      viewerId: 'alice',
    });
    assert.equal(filteredAgents.visibleActors.length, 2);

    // P1-2: resolveSpaceBaseUrl validates protocol/credentials & fails closed; refreshFeedMultiSpace uses composite keys & fails safe on colliding IDs.
    assert.equal(ms.resolveSpaceBaseUrl({ id: 'team-alpha', displayName: 'A', isShared: true, isPrimary: false, health: 'live', url: 'javascript:alert(1)' }, ''), '/stores/team-alpha');
    assert.equal(ms.resolveSpaceBaseUrl({ id: 'team-alpha', displayName: 'A', isShared: true, isPrimary: false, health: 'live', url: 'https://user:pass@evil.example/store' }, ''), '/stores/team-alpha');
    assert.equal(ms.resolveSpaceBaseUrl({ id: 'team-alpha', displayName: 'A', isShared: true, isPrimary: false, health: 'live', url: '//evil.example/store' }, ''), '/stores/team-alpha');
    assert.equal(ms.resolveSpaceBaseUrl({ id: 'team-alpha', displayName: 'A', isShared: true, isPrimary: false, health: 'live', url: 'https://spaces.example.com/s/a' }, ''), 'https://spaces.example.com/s/a');

    const collideWrap = doc.createElement('section');
    const collideFeed = doc.createElement('div');
    collideWrap.append(collideFeed);
    const collideClient = {
      baseUrl: 'http://127.0.0.1:7700',
      fetch: async (url: string) => {
        const sid = url.includes('/stores/personal/') ? 'personal' : 'team-alpha';
        return new Response(JSON.stringify({
          result: {
            Snapshot: {
              results: [
                { Nodes: [{ id: 'msg-dup', owner: 'alice', tags: ['message'], body: { text: `dup-${sid}`, channel: 'main' }, version: 1, updated_at: sid === 'personal' ? 10 : 20 }] },
                { Nodes: [] },
                { Nodes: [] },
              ],
            },
          },
        }), { status: 200 });
      },
    };
    const feedAc = new AbortController();
    const ctl = await ms.refreshFeedMultiSpace({
      doc,
      wrap: collideWrap,
      feed: collideFeed,
      client: collideClient,
      stateSpaces: spaces.slice(0, 2),
      activeSpaceId: '',
      signal: feedAc.signal,
    });
    assert.ok(ctl);
    assert.ok(ctl.metaByMsgId.has(ms.formatScopedMsgMetaKey('personal', 'msg-dup')));
    assert.ok(ctl.metaByMsgId.has(ms.formatScopedMsgMetaKey('team-alpha', 'msg-dup')));
    const sendOnDup = ctl.resolveSend({
      state: { mutate: () => {}, enqueue: () => {} } as never,
      replyTo: 'msg-dup',
      targetChannel: 'personal/main',
      visibleChannels: ctl.channels,
    });
    assert.equal(sendOnDup.effectiveChannel, 'main');
    feedAc.abort();

    // bindFeedMultiSpace and refreshFeedMultiSpace abort guards: pre-fetch (directStore /config.json) and mid-discoverMultiSpaces.
    const bindWrap = doc.createElement('section');
    const bindFeed = doc.createElement('div');
    const existingBar = doc.createElement('div');
    existingBar.dataset['part'] = 'degraded-spaces';
    bindWrap.append(existingBar, bindFeed);
    const prevDirectCfg = g['__impDirectStoreConfig'];
    const hadDirectCfg = Object.prototype.hasOwnProperty.call(g, '__impDirectStoreConfig');
    delete g['__impDirectStoreConfig'];
    try {
      let fetchCount = 0;
      const countingClient = {
        baseUrl: 'http://127.0.0.1:7700',
        directStore: true,
        fetch: async (url: string) => {
          fetchCount += 1;
          if (url === '/config.json') {
            return new Response(JSON.stringify({ stores: stateSpaces.slice(0, 2) }), { status: 200 });
          }
          return collideClient.fetch(url);
        },
      };
      const abortedAc = new AbortController();
      abortedAc.abort();
      let abortedStateReads = 0;
      const abortedCtlSig = { value: ctl as import('../multi_space.ts').FeedMultiSpaceController | null };
      ms.bindFeedMultiSpace({
        doc,
        wrap: bindWrap,
        feed: bindFeed,
        client: countingClient,
        state: {
          spaces: { get value() { abortedStateReads += 1; return []; } },
          activeSpaceId: { value: '' },
        } as never,
        paramsSig: { value: {}, peek: () => ({}) },
        signal: abortedAc.signal,
        ctlSig: abortedCtlSig,
      });
      await Promise.resolve();
      await Promise.resolve();
      await new Promise((r) => setTimeout(r, 0));
      assert.equal(fetchCount, 0);
      assert.equal(abortedStateReads, 0);
      assert.equal(abortedCtlSig.value, ctl);
      assert.equal(bindWrap.querySelector('[data-part="degraded-spaces"]'), existingBar);

      // Direct refreshFeedMultiSpace with an already-aborted signal skips discoverMultiSpaces and leaves DOM intact.
      const preAborted = await ms.refreshFeedMultiSpace({
        doc,
        wrap: bindWrap,
        feed: bindFeed,
        client: countingClient,
        stateSpaces: [],
        activeSpaceId: '',
        signal: abortedAc.signal,
      });
      assert.equal(preAborted, null);
      assert.equal(fetchCount, 0);
      assert.equal(bindWrap.querySelector('[data-part="degraded-spaces"]'), existingBar);

      // Aborting during discoverMultiSpaces returns null without fanning out reads or removing the existing bar.
      const midAc = new AbortController();
      let midFetchCount = 0;
      let resolveCfg: ((resp: Response) => void) | null = null;
      const midClient = {
        baseUrl: 'http://127.0.0.1:7700',
        directStore: true,
        fetch: (url: string) => {
          midFetchCount += 1;
          if (url === '/config.json') {
            return new Promise<Response>((res) => { resolveCfg = res; });
          }
          return collideClient.fetch(url);
        },
      };
      const midPromise = ms.refreshFeedMultiSpace({
        doc,
        wrap: bindWrap,
        feed: bindFeed,
        client: midClient,
        stateSpaces: [],
        activeSpaceId: '',
        signal: midAc.signal,
      });
      assert.equal(midFetchCount, 1);
      assert.ok(resolveCfg);
      midAc.abort();
      (resolveCfg as (resp: Response) => void)(
        new Response(JSON.stringify({ stores: stateSpaces.slice(0, 2) }), { status: 200 }),
      );
      assert.equal(await midPromise, null);
      assert.equal(midFetchCount, 1);
      assert.equal(bindWrap.querySelector('[data-part="degraded-spaces"]'), existingBar);

      const liveAc = new AbortController();
      const liveCtlSig = { value: null as import('../multi_space.ts').FeedMultiSpaceController | null };
      ms.bindFeedMultiSpace({
        doc,
        wrap: bindWrap,
        feed: bindFeed,
        client: countingClient,
        state: { spaces: { value: spaces.slice(0, 2) }, activeSpaceId: { value: '' } } as never,
        paramsSig: { value: {}, peek: () => ({}) },
        signal: liveAc.signal,
        ctlSig: liveCtlSig,
      });
      for (let i = 0; i < 20 && !liveCtlSig.value; i++) await new Promise((r) => setTimeout(r, 5));
      assert.ok(liveCtlSig.value);
      assert.equal(liveCtlSig.value.spaces.length, 2);
      assert.equal(bindWrap.querySelector('[data-part="degraded-spaces"]'), null);
      liveAc.abort();
    } finally {
      if (hadDirectCfg) g['__impDirectStoreConfig'] = prevDirectCfg;
      else delete g['__impDirectStoreConfig'];
    }
  });

  it('packages/tasks/ui: discovers spaces, merges tasks with badges/degraded bar, and routes mutations to origin storeId', async () => {
    const tms = await import('../../../tasks/ui/tasks_multi_space.ts');
    const doc = makeMiniDom();
    const spaces = await tms.discoverTaskSpaces({
      stateSpaces: [
        { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live' },
        { id: 'shared-eng', displayName: 'Shared Eng', isShared: true, isPrimary: false, health: 'live' },
        { id: 'down-space', displayName: 'Down Space', isShared: true, isPrimary: false, health: 'offline' },
      ],
    });
    assert.equal(spaces.length, 3);
    const mkResp = (store_id: string, tasks: readonly Record<string, unknown>[]) => ({
      ok: true,
      store_id,
      tasks,
      total: tasks.length,
      next_cursor_ts: null,
      next_cursor_id: null,
      proposals: [],
      triage_items: [],
      inbox_items: [],
      pending_approvals: [],
      pending_tool_access_count: 0,
      merge_train: null,
      default_defer_ms: null,
      nudge_enabled: false,
      dag_epoch: 1,
    }) as never;
    const cached = new Map([
      ['down-space', mkResp('down-space', [{ id: 'task-c', title: 'Cached task', status: 'todo', priority: 2, owner: null, reviewers: [], tags: [], updated_at: 50 }])],
    ]);
    const res = await tms.fetchMultiSpaceTasks({
      spaces,
      cachedByStore: cached,
      fetchSpace: async (sp) => sp.id === 'personal'
        ? mkResp('personal', [{ id: 'task-1', title: 'Personal task', status: 'todo', priority: 1, owner: null, reviewers: [], tags: [], updated_at: 100 }])
        : mkResp('shared-eng', [{ id: 'task-2', title: 'Shared task', status: 'in_progress', priority: 0, owner: 'worker1', reviewers: [], tags: [], updated_at: 300 }]),
    });
    assert.equal(res.tasks.length, 3);
    assert.equal(res.tasks[0]!.id, 'task-2');
    assert.equal(res.tasks[0]!.storeId, 'shared-eng');
    assert.equal(res.degraded_stores?.length, 1);

    const head = doc.createElement('div');
    tms.attachTaskSpaceBadge(doc, head, res.tasks[0]!);
    assert.equal(head.querySelector('[data-space-badge="true"]')?.textContent, '👥 Shared Eng');
    assert.equal(tms.resolveTaskItemStoreId(res.tasks[0]!, 'personal'), 'shared-eng');
    assert.equal(tms.scopedTaskKey('shared-eng', 'task-2'), 'shared-eng\0task-2');
    assert.notEqual(tms.scopedTaskKey('personal', 'task-1'), tms.scopedTaskKey('shared-eng', 'task-1'));
    assert.ok(tms.renderTasksDegradedBar(doc, res.degraded_stores ?? [])?.textContent?.includes('Down Space offline'));
  });

  it('packages/views/ui: fans out classes + instances across spaces, attaches badges, filters shared classes & renders degraded bar', async () => {
    const vms = await import('../../../views/ui/views_dashboard.ts');
    const vdom = await import('../../../views/ui/views_dom.ts');
    const doc = makeMiniDom();
    const spaces = await vms.discoverViewSpaces({
      stateSpaces: [
        { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live' },
        { id: 'team-v', displayName: 'Team Views', isShared: true, isPrimary: false, health: 'live' },
        { id: 'off-v', displayName: 'Off Views', isShared: true, isPrimary: false, health: 'offline' },
      ],
    });
    const pair = await vms.fetchMultiSpaceViews({
      spaces,
      viewerId: 'alice',
      fetchSpace: async (sp) => sp.id === 'personal'
        ? [
            { classes: [{ class: { id: 'builtin.overview', kind: 'overview', name: 'Overview' }, owner: 'alice', node_version: 1 }] as never, truncated: false },
            { instances: [{ instance: { id: 'inst-p', class_id: 'builtin.overview', surface: 'grid', placement: { workbench_scope: 'shared' } }, owner: 'alice', node_version: 1 }] as never, truncated: false },
          ]
        : [
            { classes: [{ class: { id: 'v-shared', kind: 'custom', name: 'Team KPI', federated_store_badge: true }, owner: 'bob', node_version: 1 }] as never, truncated: false },
            { instances: [{ instance: { id: 'inst-s', class_id: 'v-shared', surface: 'grid', placement: { workbench_scope: 'shared' } }, owner: 'bob', node_version: 1 }] as never, truncated: false },
          ],
    });
    assert.equal(pair.classes.length, 2);
    assert.equal(pair.classes[1]!.storeId, 'team-v');
    assert.equal(pair.classes[1]!.isShared, true);
    assert.equal(pair.instances.length, 2);
    assert.equal(pair.degradedStores.length, 1);
    assert.equal(vdom.scopedViewKey('team-v', 'v-shared'), 'team-v\0v-shared');

    const card = doc.createElement('div');
    vdom.attachViewSpaceBadge(doc, card, pair.classes[1]!);
    assert.equal(card.querySelector('[data-space-badge="true"]')?.textContent, '👥 Team Views');
    assert.ok(vdom.renderViewsDegradedBar(doc, pair.degradedStores)?.textContent?.includes('Off Views offline'));
  });

  it('packages/diff/ui: fans out changes across spaces, tags shared items, handles 401/403, and attaches badges', async () => {
    const dms = await import('../../../diff/ui/diff_direct_store.ts');
    const doc = makeMiniDom();
    const spaces = await dms.discoverDiffSpaces({
      stateSpaces: [
        { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live' },
        { id: 'team-d', displayName: 'Team Diff', isShared: true, isPrimary: false, health: 'live' },
        { id: 'revoked-d', displayName: 'Revoked Diff', isShared: true, isPrimary: false, health: 'live' },
      ],
    });
    const revoked: string[] = [];
    const list = await dms.fetchMultiSpaceChanges({
      spaces,
      onRevokeStore: (id) => revoked.push(id),
      fetchSpace: async (sp) => {
        if (sp.id === 'revoked-d') throw Object.assign(new Error('Forbidden'), { status: 403 });
        return {
          schema_version: 1,
          page: {
            items: [{
              id: `chg-${sp.id}`,
              provider: 'git',
              title: sp.displayName,
              subtitle: '',
              status: 'pending',
              updated_at_ms: sp.id === 'team-d' ? 500 : 100,
              files_changed: 1,
              insertions: 2,
              deletions: 0,
            }],
            has_more: false,
          },
          providers: [],
          review_providers: [],
        } as never;
      },
    });
    assert.deepEqual(revoked, ['revoked-d']);
    assert.equal(list.page.items[0]!.id, 'chg-team-d');
    assert.equal(list.page.items[0]!.isShared, true);
    assert.equal(list.degraded_stores?.[0]?.status, 'revoked');

    const top = doc.createElement('div');
    dms.attachDiffSpaceBadge(doc, top, list.page.items[0]!);
    assert.equal(top.querySelector('[data-space-badge="true"]')?.textContent, '👥 Team Diff');
    assert.ok(dms.renderDiffDegradedBar(doc, list.degraded_stores)?.textContent?.includes('access revoked'));
  });

  it('packages/flywheel/ui: aggregates dashboards across spaces, preserves by_space, routes actions, and renders badges', async () => {
    const fms = await import('../../../flywheel/ui/flywheel_multi_space.ts');
    const doc = makeMiniDom();
    const spaces = await fms.discoverFlywheelSpaces({
      stateSpaces: [
        { id: 'personal', displayName: 'Personal', isShared: false, isPrimary: true, health: 'live' },
        { id: 'team-fw', displayName: 'Team Flywheel', isShared: true, isPrimary: false, health: 'live' },
        { id: 'down-fw', displayName: 'Down Flywheel', isShared: true, isPrimary: false, health: 'offline' },
      ],
    });
    const out = await fms.fetchMultiSpaceDashboard({
      spaces,
      fetchSpace: async (sp) => ({
        now_ms: 1000,
        window: '24h',
        executor: 'all',
        source: 'all',
        summary: {
          active_wip: sp.id === 'team-fw' ? 1 : 0,
          queued: 0,
          pending_triage_count: 0,
          blocking_count: sp.id === 'team-fw' ? 1 : 0,
          action_needed_count: 0,
          auto_fixing_count: sp.id === 'personal' ? 1 : 0,
          needs_you_count: sp.id === 'team-fw' ? 1 : 0,
          oldest_ready_age_ms: null,
        },
        attention_items_total: sp.id === 'team-fw' ? 1 : 0,
        attention_items: sp.id === 'team-fw'
          ? [{ id: 'att-1', subject: { type: 'cl', id: '123' }, kind: 'ready_to_mail', title: 'CL 1', severity: 'blocking', priority: 1, updated_at_ms: 200 }]
          : [],
        auto_fixing_total: sp.id === 'personal' ? 1 : 0,
        auto_fixing: sp.id === 'personal'
          ? [{ id: 'af-1', subject: { type: 'cl', id: '456' }, title: 'CL 2', updated_at_ms: 100 }]
          : [],
        executors: [{ id: `ex-${sp.id}`, name: sp.displayName }],
        sources: [{ id: `src-${sp.id}`, name: sp.displayName }],
        stages: [],
        pressure_series: { bucket_ms: 3600_000, buckets: [] },
        throughput_series: { bucket_ms: 3600_000, buckets: [] },
        items_total: 0,
        items_truncated: false,
        items: [],
      } as never),
    });
    assert.equal(out.data.attention_items.length, 1);
    assert.equal(fms.getFlywheelItemSpace(out.data.attention_items[0]!)?.storeId, 'team-fw');
    assert.equal(out.data.auto_fixing.length, 1);
    assert.equal(fms.getFlywheelItemSpace(out.data.auto_fixing[0]!)?.isShared, false);
    assert.equal(out.spacePills.find((p) => p.storeId === 'team-fw')?.needsYouCount, 1);
    assert.equal(out.degradedStores.length, 1);
    assert.ok(fms.renderFlywheelDegradedBar(doc, out.degradedStores)?.textContent?.includes('Down Flywheel offline'));

    const head = doc.createElement('div');
    fms.attachFlywheelSpaceBadge(doc, head, fms.getFlywheelItemSpace(out.data.attention_items[0]!));
    assert.equal(head.querySelector('[data-space-badge="true"]')?.textContent, '👥 Team Flywheel');
    const pills = fms.renderFlywheelSpacePills(doc, out.spacePills, '', () => {});
    assert.ok(pills);
  });
});
