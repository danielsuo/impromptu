// Unit tests for Unified Blocks plugin provenance/block gate & `<imp-frame>` host
// (`packages/workbench/ui/frame_host.ts` + `shell.ts` manifest/cache/registry wiring, `task-309`).

import assert from 'node:assert/strict';
import { existsSync, readFileSync } from 'node:fs';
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
  (globalThis as Record<string, unknown>)['HTMLElement'] = class {};
}

const SHA_A = '0123456789abcdef';
const SHA_B = 'fedcba9876543210';
const SHA_U = 'aaaaaaaaaaaaaaaa';

class FakeNode {
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly attributes = new Map<string, string>();
  readonly children: FakeNode[] = [];
  readonly listeners = new Map<string, Set<(ev: unknown) => void>>();
  parentElement: FakeNode | null = null;
  kind?: string;
  title = '';
  description = '';
  protocol?: string;
  maxHeight?: number | 'fill';
  capabilities?: unknown;
  commitPolicy?: unknown;
  hostBridge?: unknown;
  srcUrl?: string;
  readonly sentParams: unknown[] = [];

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  setAttribute(k: string, v: string): void { this.attributes.set(k, String(v)); }
  getAttribute(k: string): string | null { return this.attributes.get(k) ?? null; }
  removeAttribute(k: string): void { this.attributes.delete(k); }
  hasAttribute(k: string): boolean { return this.attributes.has(k); }
  replaceChildren(...nodes: FakeNode[]): void {
    for (const c of this.children) c.parentElement = null;
    this.children.length = 0;
    for (const n of nodes) {
      n.parentElement = this;
      this.children.push(n);
    }
  }
  appendChild(n: FakeNode): FakeNode {
    n.parentElement = this;
    this.children.push(n);
    return n;
  }
  remove(): void {
    if (!this.parentElement) return;
    const idx = this.parentElement.children.indexOf(this);
    if (idx >= 0) this.parentElement.children.splice(idx, 1);
    this.parentElement = null;
  }
  addEventListener(type: string, fn: (ev: unknown) => void, opts?: { readonly signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    set.add(fn);
    opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
  }
  dispatchFake(type: string, detail?: unknown): void {
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn({ type, detail });
  }
  sendParams(params: unknown): boolean {
    this.sentParams.push(params);
    return true;
  }
}

class FakeDoc {
  readonly documentElement: FakeNode;
  readonly activeElement: FakeNode | null = null;
  constructor() {
    this.documentElement = new FakeNode('html', this);
  }
  createElement(tag: string): FakeNode {
    return new FakeNode(tag, this);
  }
}

describe('packages/workbench/ui/frame_host — provenance/block gate & frame host (task-309)', () => {
  it('1. enforces fail-closed G1 provenance on isFirstPartyPluginEntry, parseWorkbenchPluginManifest, and cache round-trip', async () => {
    const { createImpClient } = await import('@imp/core/host/client');
    const wb = await import('../index');

    // Only untainted `trust: 'first-party'` + `ring: 'ring1a' | 'ring1b'` qualifies for main frame.
    assert.equal(wb.isFirstPartyPluginEntry({ trust: 'first-party', ring: 'ring1a' }), true);
    assert.equal(wb.isFirstPartyPluginEntry({ trust: 'first-party', ring: 'ring1b' }), true);
    assert.equal(wb.isFirstPartyPluginEntry({ trust: 'first-party', ring: 'ring1a', tainted: false }), true);
    for (const bad of [
      null,
      undefined,
      {},
      { trust: 'first-party' },
      { ring: 'ring1a' },
      { trust: 'first-party', ring: 'ring1a', tainted: true },
      { trust: 'first-party', ring: 'ring2' as const },
      { trust: 'first-party', ring: 'ring3a' as const },
      { trust: 'first-party', ring: 'ring3b' as const },
      { trust: 'sandboxed', ring: 'ring1a' as const },
      { trust: 'sandboxed', ring: 'ring2' as const },
      { trust: 'sandboxed', ring: 'ring3a' as const },
      { trust: 'sandboxed', ring: 'ring3b' as const },
    ]) {
      assert.equal(wb.isFirstPartyPluginEntry(bad), false, `must reject ${JSON.stringify(bad)}`);
    }

    const client = createImpClient({ baseUrl: '/imp' });
    const frameBlock = (kind: string) => ({
      kind,
      title: 'Frame Card',
      capabilities: { capabilities: ['state.read'], reads: ['nodes'] },
      representations: [
        { paradigm: 'imp.module@1', min_version: 1, max_version: 1, offline: 'interactive', entry: 'ui/dist/index.js' },
        { paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/frame.js' },
      ],
    });
    const r3bBlock = {
      kind: 'repo_local.doc',
      title: 'Repo Note',
      capabilities: {
        capabilities: ['ui.read', 'state.read', 'state.write', 'ui.navigate', 'plugin.action:save'],
        reads: ['nodes'],
        writes: ['nodes'],
      },
      representations: [
        { paradigm: 'imp.module@1', min_version: 1, max_version: 1, offline: 'interactive', entry: 'ui/dist/index.js' },
        { paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/frame.js' },
        { paradigm: 'mcp.app@2026-01-26', min_version: 1, max_version: 1, offline: 'online_only', resource_uri: 'ui://repo_local/app' },
        { paradigm: 'imp.doc@1', min_version: 1, max_version: 1, offline: 'snapshot', spec_ref: 'ui/doc.json' },
      ],
    };

    const parsed = wb.parseWorkbenchPluginManifest({
      ui_version: 'v1',
      asset_manifest_hash: SHA_A,
      enabled: [
        // Valid Ring 1a & Ring 1b 1P entries.
        {
          name: 'swarm',
          sha16: SHA_A,
          trust: 'first-party',
          ring: 'ring1a',
          entryUrl: `/imp/plugin-assets/swarm/${SHA_A}/ui/dist/index.js`,
          styleBundleUrl: `/imp/plugin-assets/swarm/${SHA_A}/ui/bundle.css`,
          styleUrls: [`/imp/plugin-assets/swarm/${SHA_A}/ui/swarm.css`],
          omnibox: { enabled: true },
          layouts: [{ id: 'feed', title: 'Feed' }],
        },
        {
          name: 'distro_pack',
          sha16: SHA_B,
          trust: 'first-party',
          ring: 'ring1b',
          entryUrl: `/imp/plugin-assets/distro_pack/${SHA_B}/ui/dist/index.js`,
        },
        // Forged / missing provenance with entryUrl must all drop fail-closed.
        { name: 'missing_trust', sha16: SHA_A, entryUrl: `/imp/plugin-assets/missing_trust/${SHA_A}/ui/dist/index.js` },
        { name: 'missing_ring', sha16: SHA_A, trust: 'first-party', entryUrl: `/imp/plugin-assets/missing_ring/${SHA_A}/ui/dist/index.js` },
        { name: 'forged_r2_1p', sha16: SHA_A, trust: 'first-party', ring: 'ring2', entryUrl: `/imp/plugin-assets/forged_r2_1p/${SHA_A}/ui/dist/index.js`, blocks: [frameBlock('forged_r2_1p.card')] },
        { name: 'forged_r1_sbx', sha16: SHA_A, trust: 'sandboxed', ring: 'ring1a', entryUrl: `/imp/plugin-assets/forged_r1_sbx/${SHA_A}/ui/dist/index.js`, blocks: [frameBlock('forged_r1_sbx.card')] },
        { name: 'tainted_1p', sha16: SHA_A, trust: 'first-party', ring: 'ring1a', tainted: true, entryUrl: `/imp/plugin-assets/tainted_1p/${SHA_A}/ui/dist/index.js` },
        { name: 'ring0_bad', sha16: SHA_A, trust: 'first-party', ring: 'ring0', entryUrl: `/imp/plugin-assets/ring0_bad/${SHA_A}/ui/dist/index.js` },
        // Ring 2 with no entryUrl + blocks kept; forged entryUrl/bootUrl/styles/layouts/omnibox/JS assets stripped.
        {
          name: 'ext-oop',
          sha16: SHA_A,
          trust: 'sandboxed',
          ring: 'ring2',
          entryUrl: `/imp/plugin-assets/ext-oop/${SHA_A}/ui/dist/index.js`,
          bootUrl: `/imp/plugin-assets/ext-oop/${SHA_A}/ui/dist/boot.js`,
          styleBundleUrl: `/imp/plugin-assets/ext-oop/${SHA_A}/ui/bundle.css`,
          styleUrls: [`/imp/plugin-assets/ext-oop/${SHA_A}/ui/evil.css`],
          assetUrls: [`/imp/plugin-assets/ext-oop/${SHA_A}/ui/dist/index.js`],
          omnibox: { enabled: true },
          layouts: [{ id: 'hijack', title: 'Hijack' }],
          blocks: [
            frameBlock('ext_oop.card'),
            // Namespace spoofing into `swarm.*` must be dropped.
            frameBlock('swarm.hijack'),
          ],
        },
        // Ring 2 with only `imp.module@1` drops after Stage-A stripping.
        {
          name: 'mod_only',
          sha16: SHA_A,
          trust: 'sandboxed',
          ring: 'ring2',
          blocks: [{
            kind: 'mod_only.bad',
            title: 'Bad',
            capabilities: { capabilities: [] },
            representations: [{ paradigm: 'imp.module@1', min_version: 1, max_version: 1, offline: 'interactive', entry: 'ui/dist/index.js' }],
          }],
        },
        // Ring 3a operator plugin stays sandboxed (`imp.frame@1` kept, `imp.module@1` stripped, entryUrl stripped).
        {
          name: 'op_notes',
          sha16: SHA_B,
          trust: 'sandboxed',
          ring: 'ring3a',
          entryUrl: `/imp/plugin-assets/op_notes/${SHA_B}/ui/dist/index.js`,
          blocks: [frameBlock('op_notes.pad')],
        },
        // Ring 3b repo-local clamped to declarative-only + tainted: true + read-only caps; only JSON spec_ref precached.
        {
          name: 'repo_local',
          sha16: SHA_B,
          trust: 'sandboxed',
          ring: 'ring3b',
          entryUrl: `/imp/plugin-assets/repo_local/${SHA_B}/ui/dist/index.js`,
          styleUrls: [`/imp/plugin-assets/repo_local/${SHA_B}/ui/evil.css`],
          assetUrls: [
            `/imp/plugin-assets/repo_local/${SHA_B}/ui/dist/index.js`,
            `/imp/plugin-assets/repo_local/${SHA_B}/ui/doc.json`,
            `/imp/plugin-assets/swarm/${SHA_A}/ui/doc.json`,
          ],
          blocks: [r3bBlock],
        },
      ],
      disabled: ['off_plugin'],
    }, client);

    assert.deepEqual(
      parsed.enabled.map((e) => e.name),
      ['swarm', 'distro_pack', 'ext-oop', 'op_notes', 'repo_local'],
    );

    const ext = parsed.enabled.find((e) => e.name === 'ext-oop')!;
    assert.equal(ext.trust, 'sandboxed');
    assert.equal(ext.ring, 'ring2');
    assert.equal(ext.sha16, SHA_A);
    assert.equal(ext.entryUrl, undefined);
    assert.equal(ext.bootUrl, undefined);
    assert.equal(ext.styleUrls, undefined);
    assert.equal(ext.styleBundleUrl, undefined);
    assert.equal(ext.layouts, undefined);
    assert.equal(ext.omnibox, undefined);
    assert.equal(ext.assetUrls, undefined);
    assert.deepEqual(ext.blocks?.map((b) => b.kind), ['ext_oop.card']);
    assert.deepEqual(ext.blocks?.[0]?.representations.map((r) => r.paradigm), ['imp.frame@1']);

    const r3a = parsed.enabled.find((e) => e.name === 'op_notes')!;
    assert.equal(r3a.trust, 'sandboxed');
    assert.equal(r3a.ring, 'ring3a');
    assert.equal(r3a.tainted, undefined);
    assert.equal(r3a.entryUrl, undefined);
    assert.deepEqual(r3a.blocks?.[0]?.representations.map((r) => r.paradigm), ['imp.frame@1']);

    const r3b = parsed.enabled.find((e) => e.name === 'repo_local')!;
    assert.equal(r3b.trust, 'sandboxed');
    assert.equal(r3b.ring, 'ring3b');
    assert.equal(r3b.tainted, true);
    assert.equal(r3b.entryUrl, undefined);
    assert.deepEqual(r3b.assetUrls, [`/imp/plugin-assets/repo_local/${SHA_B}/ui/doc.json`]);
    assert.deepEqual(r3b.blocks?.[0]?.representations.map((r) => r.paradigm), ['imp.doc@1']);
    assert.deepEqual(r3b.blocks?.[0]?.capabilities, {
      capabilities: ['ui.read', 'state.read'],
      reads: ['nodes'],
      tainted: true,
    });

    // Offline cache serialization round-trips provenance + blocks while keeping non-1P main-frame fields omitted.
    const cached = wb.serializePluginManifestForCache(parsed, '/imp');
    const reparsed = wb.parseWorkbenchPluginManifest(cached, client);
    assert.deepEqual(reparsed, parsed);

    // Non-1P capability discipline: wildcards, unscoped state.read/write, and shell/agent.spawn/plugin.action fail closed.
    for (const badCaps of [
      { capabilities: ['shell'] },
      { capabilities: ['agent.spawn'] },
      { capabilities: ['plugin.action'] },
      { capabilities: ['plugin.action:*'] },
      { capabilities: ['state.read'] },
      { capabilities: ['state.read'], reads: ['*'] },
      { capabilities: ['state.read'], reads: ['kind:*'] },
      { capabilities: ['state.write'], writes: [] },
      { capabilities: ['state.write'], writes: ['*'] },
    ]) {
      const res = wb.parsePluginBlocks([{
        kind: 'ext.bad',
        title: 'Bad',
        capabilities: badCaps,
        representations: [{ paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/f.js' }],
      }], 'ext', { firstParty: false, ring: 'ring2' });
      assert.equal(res.length, 0, `must drop forbidden non-1P caps ${JSON.stringify(badCaps)}`);
    }
  });

  it('2. enforces allowFirstParty: false, reconciles imp.frame@1 / imp.doc@1 / imp.view@1 (+ ring3b/tainted clamp), and cleans up on disable/remove', async () => {
    const { createImpClient } = await import('@imp/core/host/client');
    const { createDispatcher } = await import('@imp/core/dispatch');
    const { signal } = await import('@imp/core/reactive');
    const { createWebMcpRegistry } = await import('@imp/core/webmcp/registry');
    const { WidgetError, createWidgetRegistry } = await import('@imp/core/widgets');
    const { resolveTheme } = await import('@imp/theme');
    const wb = await import('../index');

    const ac = new AbortController();
    const doc = new FakeDoc();
    const fetched: string[] = [];
    const specs: Record<string, unknown> = {
      [`/imp/plugin-assets/repo_local/${SHA_B}/ui/doc.json`]: {
        schemaVersion: 1,
        id: 'repo_local.doc',
        title: 'Repo Doc',
        capabilities: {
          capabilities: ['ui.read', 'state.read', 'state.write'],
          reads: ['nodes'],
          writes: ['nodes'],
        },
        commands: [
          { id: 'repo_local.read', title: 'Read', description: 'Read', door: 'read', capabilities: ['ui.read'] },
          { id: 'repo_local.mut', title: 'Mut', description: 'Mut', door: 'two-way', capabilities: ['state.write'] },
        ],
        root: { id: 'root', tag: 'imp-state-card', props: { kind: 'empty', title: 'Repo Doc' } },
      },
      [`/imp/plugin-assets/view_ext/${SHA_A}/ui/view.json`]: {
        v: 1,
        id: 'view_ext.summary',
        title: 'View Summary',
        surfaceTainted: true,
        atoms: [{ kind: 'markdown', template: 'Read-only view summary' }],
      },
    };
    const client = createImpClient({
      baseUrl: '/imp',
      fetch: async (url) => {
        fetched.push(String(url));
        const body = specs[String(url)];
        return body
          ? new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' } })
          : new Response('not found', { status: 404 });
      },
    });
    const dispatcher = createDispatcher();
    const webmcp = createWebMcpRegistry({ dispatcher, document: doc as unknown as Document });
    let offline = false;
    const syncSig = signal({
      storeId: 'default',
      phase: 'live' as 'live' | 'offline',
      lastSeq: 0,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
    });
    const localSignals = new Map<string, ReturnType<typeof signal>>();
    const uiState = {
      sync: syncSig,
      mutate: async () => ({ ok: true as const, clientOpId: 'op_1', outcome: 'applied' as const }),
      local: <T>(sc: string, k: string, fb: T) => {
        const key = `${sc}:${k}`;
        let s = localSignals.get(key);
        if (!s) { s = signal(fb); localSignals.set(key, s); }
        return s as ReturnType<typeof signal<T>>;
      },
    };
    const chords: string[] = [];
    const errors: string[] = [];
    const cleanups: string[] = [];
    const bridge = { client, dispatcher, webmcp };

    const host = wb.createWorkbenchFrameHost({
      document: doc as unknown as Document,
      client,
      basePath: '/imp',
      userAssetsSha16: SHA_U,
      signal: ac.signal,
      getRegistry: () => registry,
      getBridge: () => bridge,
      isOffline: () => offline,
      onFrameChord: (d) => chords.push(d.chord),
      onBlockRegistered: (kind) => () => cleanups.push(kind),
      onError: (m) => errors.push(m),
    });
    const registry = createWidgetRegistry({
      state: uiState,
      theme: signal(resolveTheme()),
      dispatcher,
      webmcp,
      frameFactory: host.frameFactory,
      allowFirstParty: true,
    });

    // `allowFirstParty: false` refuses non-1P `trust: 'first-party'` and `mode: 'module'` even on an `allowFirstParty: true` host registry.
    assert.throws(
      () => host.registerSandboxedWidget({
        schemaVersion: 1,
        kind: 'evil.escalate',
        title: 'Escalate',
        mode: 'frame',
        entry: 'ui/dist/index.js',
        capabilities: { capabilities: [] },
      }, { trust: 'first-party' }),
      (e: unknown) => e instanceof WidgetError && e.code === 'E_CAPABILITY_DENIED',
    );
    assert.throws(
      () => wb.registerNonFirstPartyWidget(registry, {
        schemaVersion: 1,
        kind: 'evil.mod',
        title: 'Module',
        mode: 'module',
        capabilities: { capabilities: [] },
      }, { trust: 'sandboxed', factory: () => {} }),
      (e: unknown) => e instanceof WidgetError && e.code === 'E_TRUST_DENIED',
    );

    // 1P widget cannot be shadowed by a sandboxed plugin of the same prefix.
    registry.register({
      schemaVersion: 1,
      kind: 'tasks.board',
      title: 'Tasks',
      mode: 'module',
      capabilities: { capabilities: ['ui.read'] },
    }, { trust: 'first-party', factory: () => {} });

    const manifest = wb.parseWorkbenchPluginManifest({
      enabled: [
        {
          name: 'tasks',
          sha16: SHA_A,
          trust: 'sandboxed',
          ring: 'ring2',
          blocks: [{
            kind: 'tasks.board',
            title: 'Shadow Tasks',
            capabilities: { capabilities: [] },
            representations: [{ paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/f.js' }],
          }],
        },
        {
          name: 'ext-oop',
          sha16: SHA_A,
          trust: 'sandboxed',
          ring: 'ring2',
          blocks: [{
            kind: 'ext_oop.panel',
            title: 'OOP Panel',
            capabilities: { capabilities: ['state.read'], reads: ['nodes'] },
            representations: [{ paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/panel.js' }],
          }],
        },
        {
          name: 'repo_local',
          sha16: SHA_B,
          trust: 'sandboxed',
          ring: 'ring3b',
          tainted: true,
          blocks: [{
            kind: 'repo_local.doc',
            title: 'Repo Doc',
            capabilities: { capabilities: ['ui.read', 'state.read', 'state.write'], reads: ['nodes'], writes: ['nodes'] },
            representations: [
              { paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/evil.js' },
              { paradigm: 'imp.doc@1', min_version: 1, max_version: 1, offline: 'snapshot', spec_ref: 'ui/doc.json' },
            ],
          }],
        },
        {
          name: 'view_ext',
          sha16: SHA_A,
          trust: 'sandboxed',
          ring: 'ring2',
          blocks: [{
            kind: 'view_ext.summary',
            title: 'View Summary',
            capabilities: { capabilities: ['ui.read', 'state.write'], writes: ['nodes'] },
            representations: [{ paradigm: 'imp.view@1', min_version: 1, max_version: 1, offline: 'snapshot', spec_ref: 'ui/view.json' }],
          }],
        },
      ],
      disabled: [],
    }, client);

    await host.reconcileManifest(manifest.enabled, manifest.disabled);

    // Zero double `/imp/imp` prefix on declarative spec fetches.
    assert.deepEqual(fetched.sort(), [
      `/imp/plugin-assets/repo_local/${SHA_B}/ui/doc.json`,
      `/imp/plugin-assets/view_ext/${SHA_A}/ui/view.json`,
    ]);
    assert.equal(registry.get('tasks.board')?.trust, 'first-party');
    assert.ok(errors.some((e) => e.includes('tasks.board') && e.includes('first-party')));

    const oopRec = registry.get('ext_oop.panel')!;
    assert.equal(oopRec.trust, 'sandboxed');
    assert.equal(oopRec.manifest.mode, 'frame');
    assert.equal(host.resolveFrameSrcUrl('ext_oop.panel', 'ui/dist/panel.js'), `/imp/plugin-assets/ext-oop/${SHA_A}/ui/dist/panel.js`);

    // User-assets srcUrl resolution (explicit `user-assets/<sha16>/<rel>` + `user.*` with configured sha16) and traversal/cap rejection.
    assert.equal(
      host.resolveFrameSrcUrl('custom.card', `user-assets/${SHA_U}/widgets/card.mjs`),
      `/imp/user-assets/${SHA_U}/widgets/card.mjs`,
    );
    assert.equal(
      host.resolveFrameSrcUrl('user.card', 'widgets/card.mjs'),
      `/imp/user-assets/${SHA_U}/widgets/card.mjs`,
    );
    for (const badEntry of [
      '../escape.js',
      '/plugin-assets/ext-oop/0123456789abcdef/ui/dist/panel.js',
      'https://evil.example/x.js',
      'ui/dist/.hidden.js',
      'ui/data.json',
      `${'a'.repeat(32)}/ui/dist/panel.js`,
      'user-assets/badsha/widgets/card.mjs',
      `user-assets/${SHA_U}/../leak.js`,
    ]) {
      assert.throws(() => wb.resolveSandboxFrameSrcUrl({ kind: 'custom.card', entry: badEntry }), `must reject ${badEntry}`);
    }
    assert.throws(
      () => host.resolveFrameSrcUrl('repo_local.doc', 'ui/dist/evil.js'),
      (e: unknown) => e instanceof WidgetError && e.code === 'E_TAINT_BLOCKED',
    );

    const r3bRec = registry.get('repo_local.doc')!;
    assert.equal(r3bRec.trust, 'sandboxed');
    assert.equal(r3bRec.manifest.mode, 'spec');
    assert.equal(r3bRec.manifest.capabilities.tainted, true);
    assert.equal(r3bRec.manifest.capabilities.writes, undefined);
    assert.deepEqual(r3bRec.manifest.capabilities.capabilities, ['ui.read', 'state.read']);
    assert.deepEqual(r3bRec.manifest.spec?.commands?.map((c) => c.id), ['repo_local.read']);

    const viewRec = registry.get('view_ext.summary')!;
    assert.equal(viewRec.manifest.mode, 'spec');
    assert.equal(viewRec.manifest.spec?.capabilities?.tainted, true);
    assert.deepEqual(viewRec.manifest.spec?.capabilities?.capabilities, ['ui.read']);

    // Live mount creates `<imp-frame>` with exact uncapped srcUrl, forwards params/chords/taint, and survives transient live -> offline.
    const liveRoot = doc.createElement('div');
    const liveAc = new AbortController();
    const mw = await registry.mount({
      kind: 'ext_oop.panel',
      paneId: 'pane:oop',
      root: liveRoot as unknown as HTMLElement,
      signal: liveAc.signal,
      params: { q: 'init' },
    });
    assert.equal(liveRoot.children.length, 1);
    const frame = liveRoot.children[0]!;
    assert.equal(frame.tagName, 'IMP-FRAME');
    assert.equal(frame.protocol, 'imp');
    assert.equal(frame.title, 'OOP Panel');
    assert.equal(frame.hostBridge, bridge);
    assert.deepEqual(frame.commitPolicy, { ring: 'ring2', namespace: 'ext_oop', packageName: 'ext-oop' });
    assert.equal(Object.isFrozen(frame.commitPolicy), true);
    assert.equal(frame.srcUrl, `/imp/plugin-assets/ext-oop/${SHA_A}/ui/dist/panel.js`);
    assert.deepEqual(frame.capabilities, { capabilities: ['state.read'], reads: ['nodes'] });
    frame.dispatchFake('imp-ready', { frameId: 'f1', protocol: 'imp' });
    assert.deepEqual(frame.sentParams.map((p) => ({ ...(p as Record<string, unknown>) })), [{ q: 'init' }]);
    mw.setParams({ q: 'updated' });
    assert.deepEqual(frame.sentParams.map((p) => ({ ...(p as Record<string, unknown>) })), [{ q: 'init' }, { q: 'updated' }]);
    frame.dispatchFake('imp-frame-chord', { frameId: 'f1', chord: 'Mod+Shift+p', dir: 'prev' });
    frame.dispatchFake('imp-frame-chord', { frameId: 'f1', chord: 'Mod+2', dir: 'prev' });
    assert.deepEqual(chords, ['Mod+Shift+p', 'Mod+2']);

    // Transient `live -> offline` keeps the already-mounted `<imp-frame>` intact, while a new cold offline mount renders `<imp-state-card kind="offline">`.
    offline = true;
    syncSig.value = { ...syncSig.peek(), phase: 'offline' };
    assert.equal(liveRoot.children[0], frame, 'mounted <imp-frame> must survive transient live -> offline');

    const offRoot = doc.createElement('div');
    const offAc = new AbortController();
    await registry.mount({
      kind: 'ext_oop.panel',
      paneId: 'pane:offline',
      root: offRoot as unknown as HTMLElement,
      signal: offAc.signal,
    });
    assert.equal(offRoot.children.length, 1);
    assert.equal(offRoot.children[0]!.tagName, 'IMP-STATE-CARD');
    assert.equal(offRoot.children[0]!.kind, 'offline');
    assert.equal(offRoot.children[0]!.title, 'OOP Panel');
    offAc.abort();
    assert.equal(offRoot.children.length, 0);

    // Disabling `ext-oop` unregisters `ext_oop.panel`, invokes host cleanup, and unmounts the active frame cleanly.
    host.reconcileDisabled(['ext-oop']);
    assert.equal(registry.has('ext_oop.panel'), false);
    assert.equal(liveRoot.children.length, 0);
    assert.ok(cleanups.includes('ext_oop.panel'));

    // Removing remaining blocks on re-reconcile unregisters all managed sandboxed kinds.
    await host.reconcileManifest([], []);
    assert.deepEqual(host.managedBlockKinds(), []);
    assert.equal(registry.has('repo_local.doc'), false);
    assert.equal(registry.has('view_ext.summary'), false);
    assert.equal(registry.has('tasks.board'), true, '1P widget stays untouched');
    ac.abort();
  });

  it('3. verifies centralized UI fallback pack, shell.ts frame-host wiring, and zero window.ImpHost exposure', () => {
    const packRs = readFileSync(
      resolve(WB_UI, '../../../clients/web/embedded_assets/src/plugins/workbench.rs'),
      'utf8',
    );
    assert.ok(
      packRs.includes('"ui/dist/frame_host.js"') &&
        packRs.includes('include_bytes!("../../../../../packages/workbench/ui/dist/frame_host.js")'),
      'clients/web/embedded_assets/src/plugins/workbench.rs must embed ui/dist/frame_host.js',
    );
    const shellSrc = readFileSync(resolve(WB_UI, 'shell.ts'), 'utf8');
    const fhSrc = readFileSync(resolve(WB_UI, 'frame_host.ts'), 'utf8');
    const fhDist = readFileSync(resolve(WB_UI, 'dist/frame_host.js'), 'utf8');
    const shellDist = readFileSync(resolve(WB_UI, 'dist/shell.js'), 'utf8');
    assert.equal(/\bImpHost\b/.test(shellSrc) || /\bImpHost\b/.test(fhSrc), false, 'zero window.ImpHost globals');
    assert.match(shellSrc, /frameFactory:\s*frameHost\.frameFactory/);
    assert.match(shellSrc, /transport:\s*frameSyncTransport/);
    assert.match(shellSrc, /const frameBridge:\s*FrameHostBridge\s*=\s*\{[\s\S]*?client,[\s\S]*?dispatcher,[\s\S]*?webmcp,[\s\S]*?transport:\s*frameSyncTransport,[\s\S]*?approvedBy:[\s\S]*?storeUid:[\s\S]*?resolveCommandDoor:[\s\S]*?confirm:/);
    assert.match(shellSrc, /frame\.commitPolicy\s*=\s*pagePolicy;/);
    assert.equal(
      /from\s*['"]@imp\/components\/frame(?:\.js)?['"]|import\s*['"]@imp\/components\/frame(?:\.js)?['"]/.test(fhDist),
      false,
      'frame_host.js must not statically import @imp/components/frame',
    );
    assert.equal(
      /from\s*['"]@imp\/core\/transports\/frame(?:\.js)?['"]|import\s*['"]@imp\/core\/transports\/frame(?:\.js)?['"]/.test(fhDist),
      false,
      'frame_host.js must not statically import @imp/core/transports/frame',
    );
    assert.match(fhDist, /import\(\s*['"]@imp\/components\/frame(?:\.js)?['"]\s*\)/, 'frame_host.js must lazy-import @imp/components/frame');
    assert.equal(
      /from\s*['"]@imp\/components\/frame(?:\.js)?['"]|import\s*['"]@imp\/components\/frame(?:\.js)?['"]/.test(shellDist),
      false,
      'shell.js must not statically import @imp/components/frame',
    );
  });

  it('4. enforces W3.5b fail-closed commitPolicy, emit_allow round-trip, approver, door, and prefix-spoof isolation', async () => {
    const { createImpClient } = await import('@imp/core/host/client');
    const { createDispatcher } = await import('@imp/core/dispatch');
    const { signal } = await import('@imp/core/reactive');
    const { createWebMcpRegistry } = await import('@imp/core/webmcp/registry');
    const { createWidgetRegistry } = await import('@imp/core/widgets');
    const { resolveTheme } = await import('@imp/theme');
    const wb = await import('../index');

    // parsePluginEmitAllow: namespace-scoped, deduplicated, fail-closed on any bad entry.
    assert.deepEqual(
      wb.parsePluginEmitAllow(['race', 'race.updated', 'race.*', 'race.sub.*', 'inbox:race:w1', 'inbox:race:*', 'race.updated'], 'race'),
      ['race', 'race.updated', 'race.*', 'race.sub.*', 'inbox:race:w1', 'inbox:race:*'],
    );
    assert.deepEqual(wb.parsePluginEmitAllow(['ext_oop.done'], 'ext-oop'), ['ext_oop.done']);
    for (const bad of [
      undefined,
      [],
      ['*'],
      ['other.ev'],
      ['race.ok', 'other.ev'],
      ['node:race'],
      ['inbox:race:'],
      ['inbox:race:_bad'],
      ['inbox:race:a:b'],
      ['inbox:race:a.*'],
      ['inbox:other:w1'],
      ['race.*.*'],
      ['race..a'],
      ['race.'],
      ['race.__proto__'],
      [' race.ok'],
      ['race.ok\n'],
      Array.from({ length: 65 }, (_, i) => `race.e${i}`),
    ]) {
      assert.equal(wb.parsePluginEmitAllow(bad, 'race'), undefined, `expected reject for ${JSON.stringify(bad)}`);
    }
    assert.equal(wb.parsePluginEmitAllow(['race.ok'], '../bad'), undefined);

    // resolveFrameCommitPolicy: server-derived ring, fail-closed to ring3b on missing/invalid/tainted.
    const r2 = { name: 'race', trust: 'sandboxed' as const, ring: 'ring2' as const, emitAllow: ['race.updated'] };
    const pol = wb.resolveFrameCommitPolicy(r2, { capabilities: ['state.write'], writes: ['race:note'] });
    assert.deepEqual(pol, { ring: 'ring2', namespace: 'race', packageName: 'race', emitAllow: ['race.updated'] });
    assert.equal(Object.isFrozen(pol), true);
    assert.deepEqual(
      wb.resolveFrameCommitPolicy(r2, undefined, 'race'),
      { ring: 'ring3b', namespace: 'race', packageName: 'race' },
    );
    assert.deepEqual(
      wb.resolveFrameCommitPolicy(r2, { capabilities: ['ui.read'], tainted: true }),
      { ring: 'ring3b', namespace: 'race', packageName: 'race' },
    );
    assert.deepEqual(
      wb.resolveFrameCommitPolicy({ ...r2, tainted: true }, { capabilities: ['ui.read'] }),
      { ring: 'ring3b', namespace: 'race', packageName: 'race' },
    );
    assert.deepEqual(
      wb.resolveFrameCommitPolicy({ name: 'race', trust: 'first-party', ring: 'ring2' }, { capabilities: ['ui.read'] }, 'race.card'),
      { ring: 'ring3b', namespace: 'race' },
    );
    assert.deepEqual(
      wb.resolveFrameCommitPolicy(undefined, { capabilities: ['ui.read'] }, 'custom.user_card'),
      { ring: 'ring3b', namespace: 'custom' },
    );
    assert.deepEqual(
      wb.resolveFrameCommitPolicy({ name: 'computer', trust: 'first-party', ring: 'ring1a' }, { capabilities: ['ui.read'] }),
      { ring: 'ring1a', namespace: 'computer', packageName: 'computer' },
    );

    // resolveFrameApprover: never falls back past a non-human or malformed viewerPrincipal.
    assert.equal(wb.resolveFrameApprover('human:alice', 'bob'), 'human:alice');
    assert.equal(wb.resolveFrameApprover('  human:alice.smith  ', ''), 'human:alice.smith');
    assert.equal(wb.resolveFrameApprover('', 'alice'), 'human:alice');
    for (const [p, u] of [
      ['agent:w1', 'alice'],
      ['role:lead', 'alice'],
      ['store:sys', 'alice'],
      ['human:', 'alice'],
      ['human:__proto__', 'alice'],
      ['human:a.constructor', 'alice'],
      ['human:..', 'alice'],
      ['human:bad id', 'alice'],
      ['', 'agent:w1'],
      ['', ''],
      [null, undefined],
    ] as const) {
      assert.equal(wb.resolveFrameApprover(p, u), undefined, `expected undefined for (${p}, ${u})`);
    }

    // resolveFrameDoor: strictest of two optional doors, undefined when unknown.
    assert.equal(wb.resolveFrameDoor(undefined, undefined), undefined);
    assert.equal(wb.resolveFrameDoor('read', undefined), 'read');
    assert.equal(wb.resolveFrameDoor('read', 'two-way'), 'two_way');
    assert.equal(wb.resolveFrameDoor('two-way', 'read'), 'two_way');
    assert.equal(wb.resolveFrameDoor('read', 'one-way'), 'one_way');
    assert.equal(wb.resolveFrameDoor('one-way', 'two-way'), 'one_way');

    // Manifest parse + cache round-trip keeps valid untainted emit_allow and strips tainted/malformed.
    const client = createImpClient({ baseUrl: '/imp' });
    const mkFrameBlock = (kind: string) => ({
      kind,
      title: kind,
      capabilities: { capabilities: ['ui.read', 'state.write'], writes: [`${kind.split('.')[0]}:note`] },
      representations: [{ paradigm: 'imp.frame@1', min_version: 1, max_version: 1, offline: 'online_only', entry: 'ui/dist/panel.js' }],
    });
    const mf = wb.parseWorkbenchPluginManifest({
      enabled: [
        { name: 'race', sha16: SHA_A, trust: 'sandboxed', ring: 'ring2', emit_allow: ['race.updated', 'inbox:race:w1'], blocks: [mkFrameBlock('race.panel')] },
        { name: 'bad_emit', sha16: SHA_A, trust: 'sandboxed', ring: 'ring2', emit_allow: ['*'], blocks: [mkFrameBlock('bad_emit.panel')] },
        {
          name: 'tainted_p',
          sha16: SHA_B,
          trust: 'sandboxed',
          ring: 'ring3b',
          emit_allow: ['tainted_p.ev'],
          blocks: [{
            kind: 'tainted_p.doc',
            title: 'Doc',
            capabilities: { capabilities: ['ui.read'] },
            representations: [{ paradigm: 'imp.doc@1', min_version: 1, max_version: 1, offline: 'snapshot' }],
          }],
        },
        { name: 'fp_plug', sha16: SHA_A, trust: 'first-party', ring: 'ring1a', emit_allow: ['fp_plug.ev'], blocks: [mkFrameBlock('fp_plug.panel')] },
      ],
      disabled: [],
    }, client);
    const rt = wb.parseWorkbenchPluginManifest(wb.serializePluginManifestForCache(mf, '/imp'), client);
    assert.deepEqual(rt.enabled.find((e) => e.name === 'race')?.emitAllow, ['race.updated', 'inbox:race:w1']);
    assert.equal(rt.enabled.find((e) => e.name === 'bad_emit')?.emitAllow, undefined);
    assert.equal(rt.enabled.find((e) => e.name === 'tainted_p')?.emitAllow, undefined);
    assert.deepEqual(rt.enabled.find((e) => e.name === 'fp_plug')?.emitAllow, ['fp_plug.ev']);

    // frameFactory: preserves bridge identity, updates commitPolicy on taint, re-registers on emit_allow
    // change, and blocks user-assets / sandboxed prefix spoofing against installed & ring1a plugins.
    const ac = new AbortController();
    const doc = new FakeDoc();
    const dispatcher = createDispatcher();
    const webmcp = createWebMcpRegistry({ dispatcher, document: doc as unknown as Document });
    let surfaceTainted = false;
    const cleanups: string[] = [];
    const bridge = {
      client,
      dispatcher,
      webmcp,
      approvedBy: () => 'human:alice',
      storeUid: (sid: string) => (sid === 'default' ? 'uid-123' : undefined),
      resolveCommandDoor: () => 'one_way' as const,
    };
    const host = wb.createWorkbenchFrameHost({
      document: doc as unknown as Document,
      client,
      basePath: '/imp',
      userAssetsSha16: SHA_U,
      signal: ac.signal,
      getRegistry: () => registry,
      getBridge: () => bridge,
      isOffline: () => false,
      onBlockRegistered: (kind) => () => cleanups.push(kind),
    });
    const registry = createWidgetRegistry({
      state: {
        sync: signal({ storeId: 'default', phase: 'live' as const, lastSeq: 0, pendingCount: 0, conflictCount: 0, unknownCount: 0 }),
        mutate: async () => ({ ok: true as const, clientOpId: 'op_1', outcome: 'applied' as const }),
        local: <T>(_sc: string, _k: string, fb: T) => signal(fb),
      },
      theme: signal(resolveTheme()),
      dispatcher,
      webmcp,
      frameFactory: host.frameFactory,
      allowFirstParty: true,
      isSurfaceTainted: () => surfaceTainted,
    });
    await host.reconcileManifest(rt.enabled, []);

    const raceRoot = doc.createElement('div');
    const raceMount = await registry.mount({ kind: 'race.panel', paneId: 'p:race', root: raceRoot as unknown as HTMLElement, signal: ac.signal });
    const raceFrame = raceRoot.children[0]!;
    assert.equal(raceFrame.hostBridge, bridge, 'hostBridge identity must be preserved');
    assert.deepEqual(raceFrame.commitPolicy, {
      ring: 'ring2',
      namespace: 'race',
      packageName: 'race',
      emitAllow: ['race.updated', 'inbox:race:w1'],
    });
    surfaceTainted = true;
    raceMount.setParams({ tick: 1 });
    assert.deepEqual(raceFrame.commitPolicy, { ring: 'ring3b', namespace: 'race', packageName: 'race' });
    surfaceTainted = false;

    // user-assets/ widget sharing prefix with `race` must NOT inherit `race`'s ring2/emitAllow.
    host.registerSandboxedWidget({
      schemaVersion: 1,
      kind: 'race.spoof',
      title: 'Spoof',
      mode: 'frame',
      entry: `user-assets/${SHA_U}/widgets/spoof.mjs`,
      capabilities: { capabilities: ['ui.read'] },
    });
    const spoofRoot = doc.createElement('div');
    await registry.mount({ kind: 'race.spoof', paneId: 'p:spoof', root: spoofRoot as unknown as HTMLElement, signal: ac.signal });
    assert.deepEqual(spoofRoot.children[0]!.commitPolicy, { ring: 'ring3b', namespace: 'race' });

    // Non-manifest sandboxed widget sharing prefix with `race` (even with relative entry) must NOT inherit `race`'s ring2/emitAllow.
    host.registerSandboxedWidget({
      schemaVersion: 1,
      kind: 'race.unmanaged',
      title: 'Unmanaged',
      mode: 'frame',
      entry: 'ui/dist/panel.js',
      capabilities: { capabilities: ['state.write'], writes: ['race:note'] },
    });
    const unmgRoot = doc.createElement('div');
    await registry.mount({ kind: 'race.unmanaged', paneId: 'p:unmg', root: unmgRoot as unknown as HTMLElement, signal: ac.signal });
    assert.deepEqual(unmgRoot.children[0]!.commitPolicy, { ring: 'ring3b', namespace: 'race' });

    // Sandboxed widget sharing prefix with `ring1a` `fp_plug` must NOT inherit `ring1a`.
    host.registerSandboxedWidget({
      schemaVersion: 1,
      kind: 'fp_plug.spoof',
      title: 'FP Spoof',
      mode: 'frame',
      entry: 'ui/dist/panel.js',
      capabilities: { capabilities: ['ui.read'] },
    });
    const fpSpoofRoot = doc.createElement('div');
    await registry.mount({ kind: 'fp_plug.spoof', paneId: 'p:fpspoof', root: fpSpoofRoot as unknown as HTMLElement, signal: ac.signal });
    assert.deepEqual(fpSpoofRoot.children[0]!.commitPolicy, { ring: 'ring3b', namespace: 'fp_plug' });

    // Changing emit_allow in reconcileManifest updates blockSignature and drops the old registration.
    const nextEntries = rt.enabled.map((e) => (e.name === 'race' ? { ...e, emitAllow: ['race.updated'] } : e));
    await host.reconcileManifest(nextEntries, []);
    assert.ok(cleanups.includes('race.panel'), 'emit_allow change must re-register managed block');
    const raceRoot2 = doc.createElement('div');
    await registry.mount({ kind: 'race.panel', paneId: 'p:race2', root: raceRoot2 as unknown as HTMLElement, signal: ac.signal });
    assert.deepEqual(raceRoot2.children[0]!.commitPolicy, {
      ring: 'ring2',
      namespace: 'race',
      packageName: 'race',
      emitAllow: ['race.updated'],
    });
    ac.abort();
  });

  it('delays blob URL revocation in triggerHostBlobDownload so Safari/iOS downloads are not truncated', async () => {
    const { HOST_BLOB_DOWNLOAD_REVOKE_MS, triggerHostBlobDownload } = await import('../frame_host.ts');
    assert.equal(HOST_BLOB_DOWNLOAD_REVOKE_MS, 60_000);
    const origSetTimeout = globalThis.setTimeout;
    const origCreate = URL.createObjectURL;
    const origRevoke = URL.revokeObjectURL;
    const scheduled: Array<{ fn: () => void; ms: number; unreffed: boolean }> = [];
    const revoked: string[] = [];
    let clicked = false;
    let removed = false;
    let appended = false;
    const anchor = {
      href: '',
      download: '',
      rel: '',
      style: { display: '' },
      click: () => { clicked = true; },
      remove: () => { removed = true; },
    };
    const fakeDoc = {
      body: { appendChild: () => { appended = true; } },
      createElement: () => anchor,
    } as unknown as Document;
    URL.createObjectURL = () => 'blob:https://imp.example.test/dl-1';
    URL.revokeObjectURL = (u: string) => { revoked.push(u); };
    globalThis.setTimeout = ((fn: () => void, ms?: number) => {
      const rec = { fn, ms: ms ?? 0, unreffed: false };
      scheduled.push(rec);
      return { unref: () => { rec.unreffed = true; } };
    }) as unknown as typeof setTimeout;
    try {
      const ok = triggerHostBlobDownload(fakeDoc, {
        filename: 'report.png',
        mime: 'image/png',
        bytes: new Uint8Array([1, 2, 3]),
      });
      assert.equal(ok, true);
      assert.equal(appended, true);
      assert.equal(clicked, true);
      assert.equal(removed, true);
      assert.equal(anchor.download, 'report.png');
      assert.deepEqual(revoked, []);
      assert.equal(scheduled.length, 1);
      assert.equal(scheduled[0]!.ms, 60_000);
      assert.equal(scheduled[0]!.unreffed, true);
      scheduled[0]!.fn();
      assert.deepEqual(revoked, ['blob:https://imp.example.test/dl-1']);
    } finally {
      globalThis.setTimeout = origSetTimeout;
      URL.createObjectURL = origCreate;
      URL.revokeObjectURL = origRevoke;
    }
  });
});
