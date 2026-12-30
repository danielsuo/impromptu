// Unit tests for live `ui_construct` progressive mount host, hydration, and `DeclarativeCommand.call`
// (`packages/workbench/ui/construct_host.ts` + `shell.ts` backend/SSE wiring, `task-280`).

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

class FakeEl {
  readonly nodeType = 1;
  readonly tagName: string;
  readonly ownerDocument: FakeDoc;
  readonly dataset: Record<string, string> = {};
  readonly attrs = new Map<string, string>();
  readonly children: FakeEl[] = [];
  readonly listeners = new Map<string, Set<(ev: unknown) => void>>();
  parentElement: FakeEl | null = null;
  id = '';
  className = '';
  type = '';
  hidden = false;
  inert = false;
  tabIndex = 0;
  textContent = '';
  kind?: string;
  title = '';
  description = '';
  src?: string;
  focusCalls = 0;

  constructor(tag: string, doc: FakeDoc) {
    this.tagName = tag.toUpperCase();
    this.ownerDocument = doc;
  }
  get parentNode(): FakeEl | null { return this.parentElement; }
  get firstChild(): FakeEl | null { return this.children[0] ?? null; }
  get isConnected(): boolean {
    for (let n: FakeEl | null = this; n; n = n.parentElement) {
      if (n === this.ownerDocument.body) return true;
    }
    return false;
  }
  setAttribute(k: string, v: string): void { this.attrs.set(k, String(v)); }
  getAttribute(k: string): string | null { return this.attrs.get(k) ?? null; }
  hasAttribute(k: string): boolean { return this.attrs.has(k); }
  removeAttribute(k: string): void { this.attrs.delete(k); }
  appendChild(c: FakeEl): FakeEl {
    c.remove();
    c.parentElement = this;
    this.children.push(c);
    return c;
  }
  insertBefore(c: FakeEl, ref: FakeEl | null): FakeEl {
    c.remove();
    c.parentElement = this;
    const idx = ref ? this.children.indexOf(ref) : -1;
    if (idx >= 0) this.children.splice(idx, 0, c);
    else this.children.push(c);
    return c;
  }
  replaceChildren(...nodes: FakeEl[]): void {
    for (const c of this.children) c.parentElement = null;
    this.children.length = 0;
    for (const n of nodes) this.appendChild(n);
  }
  remove(): void {
    if (!this.parentElement) return;
    const idx = this.parentElement.children.indexOf(this);
    if (idx >= 0) this.parentElement.children.splice(idx, 1);
    this.parentElement = null;
  }
  contains(target: FakeEl | null): boolean {
    for (let n = target; n; n = n.parentElement) {
      if (n === this) return true;
    }
    return false;
  }
  focus(): void {
    this.focusCalls += 1;
    this.ownerDocument.activeElement = this;
  }
  addEventListener(type: string, fn: (ev: unknown) => void, opts?: { readonly signal?: AbortSignal }): void {
    if (opts?.signal?.aborted) return;
    let set = this.listeners.get(type);
    if (!set) { set = new Set(); this.listeners.set(type, set); }
    set.add(fn);
    opts?.signal?.addEventListener('abort', () => set?.delete(fn), { once: true });
  }
  removeEventListener(type: string, fn: (ev: unknown) => void): void {
    this.listeners.get(type)?.delete(fn);
  }
  emit(type: string, extra: Record<string, unknown> = {}): void {
    const ev = { type, target: this, defaultPrevented: false, preventDefault() { this.defaultPrevented = true; }, ...extra };
    for (const fn of [...(this.listeners.get(type) ?? [])]) fn(ev);
  }
  all(): FakeEl[] {
    const out: FakeEl[] = [this];
    for (const c of this.children) out.push(...c.all());
    return out;
  }
  find(pred: (el: FakeEl) => boolean): FakeEl | undefined {
    return this.all().find(pred);
  }
}

class FakeDoc {
  readonly documentElement: FakeEl;
  readonly body: FakeEl;
  activeElement: FakeEl | null = null;
  constructor() {
    this.documentElement = new FakeEl('html', this);
    this.body = new FakeEl('body', this);
    this.documentElement.appendChild(this.body);
  }
  createElement(tag: string): FakeEl {
    return new FakeEl(tag, this);
  }
}

function makeMemoryStorage() {
  const map = new Map<string, string>();
  return {
    map,
    getItem: (k: string) => map.get(k) ?? null,
    setItem: (k: string, v: string) => { map.set(k, v); },
    removeItem: (k: string) => { map.delete(k); },
  };
}

const flush = () => new Promise<void>((r) => setTimeout(r, 15));

describe('packages/workbench/ui/construct_host — progressive mount, hydration & callAction (task-280)', () => {
  it('1. enforces sandboxed capability manifests, taint clamping, XSS-safe text, and proto-key rejection', async () => {
    const wb = await import('../construct_host.ts');
    const { FIRST_PARTY_MANIFEST } = await import('../../../../clients/web/core/doors.ts');

    const base = wb.parseSandboxedConstructManifest(undefined);
    assert.ok(base);
    assert.notEqual(base, FIRST_PARTY_MANIFEST);
    assert.deepEqual(base.capabilities, ['ui.read']);

    // Forbidden/wildcard sandbox capabilities fail closed.
    for (const bad of [
      { capabilities: ['shell'] },
      { capabilities: ['agent.spawn'] },
      { capabilities: ['plugin.action'] },
      { capabilities: ['plugin.action:*'] },
      { capabilities: ['plugin.action:demo:*'] },
      { capabilities: ['state.read'], reads: ['*'] },
      { capabilities: ['state.read'] },
      { capabilities: ['state.write'], writes: ['task:*'] },
      { capabilities: ['state.write'] },
    ]) {
      assert.equal(wb.parseSandboxedConstructManifest(bad), null, `expected null for ${JSON.stringify(bad)}`);
    }

    // Strips ui.layout/ui.clipboard and keeps explicit scoped capabilities.
    const scoped = wb.parseSandboxedConstructManifest({
      capabilities: ['ui.layout', 'ui.clipboard', 'state.read:task', 'plugin.action:demo.panel.ping'],
      reads: ['task'],
    });
    assert.ok(scoped);
    assert.notEqual(scoped, FIRST_PARTY_MANIFEST);
    assert.deepEqual(scoped.capabilities, ['ui.read', 'state.read:task', 'plugin.action:demo.panel.ping']);
    assert.deepEqual(scoped.reads, ['task']);

    // Tainted snapshot drops non-read commands, read-door `call` commands, and `open` bindings.
    const tainted = wb.parseUiConstructSnapshot({
      session_id: 'sess-taint',
      stage: 'live',
      title: '  <img src=x onerror=alert(1)>\u202E  ',
      status_text: 'Line 1\nLine 2',
      updated_at: 1000,
      view_spec: { surfaceTainted: true },
      ui_document: {
        schemaVersion: 1,
        id: 'sess-taint',
        capabilities: {
          capabilities: ['ui.read', 'state.read:task', 'state.write:task', 'plugin.action:demo.panel.ping', 'ui.navigate'],
          reads: ['task'],
          writes: ['task'],
        },
        commands: [
          { id: 'act.ro', title: 'RO', description: 'Read', door: 'read', capabilities: ['ui.read'], op: { target: 'ui.noop' } },
          { id: 'act.ro_call', title: 'RO Call', description: 'Call', door: 'read', capabilities: ['plugin.action:demo.panel.ping'], op: { call: { method: 'demo.panel.ping' } } },
          { id: 'act.mut', title: 'Mut', description: 'Mut', door: 'two-way', capabilities: ['state.write:task'], op: { AddTags: { id: 't1', tags: ['task'] } } },
        ],
        root: {
          id: 'root',
          tag: 'imp-button',
          props: { label: '<script>alert(1)</script>', door: 'one-way' },
          on: {
            'imp-action': { open: { kind: 'demo.panel' } },
            'imp-select': { command: 'act.ro' },
          },
        },
      },
    });
    assert.ok(tainted);
    assert.equal(tainted.tainted, true);
    assert.equal(tainted.title, '<img src=x onerror=alert(1)>');
    assert.equal(tainted.statusText, 'Line 1 Line 2');
    assert.deepEqual(tainted.manifest?.capabilities, ['ui.read', 'state.read:task']);
    assert.equal(tainted.manifest?.writes, undefined);
    assert.equal(tainted.manifest?.tainted, true);
    assert.deepEqual(tainted.uiDocument?.commands?.map((c) => c.id), ['act.ro']);
    const rootNode = tainted.uiDocument?.root as { on?: Record<string, unknown> };
    assert.deepEqual(Object.keys(rootNode.on ?? {}), ['imp-select']);

    // Proto-key in ui_document fails closed with E_INVALID_DOC; wildcard cap yields E_CAPABILITY_DENIED.
    const protoDoc = JSON.parse('{"schemaVersion":1,"id":"p","root":{"id":"root","tag":"imp-stack","props":{"__proto__":{"x":1}}}}');
    const protoSnap = wb.parseUiConstructSnapshot({ session_id: 'sess-proto', stage: 'live', ui_document: protoDoc });
    assert.equal(protoSnap?.manifestError, 'E_INVALID_DOC');
    const wildSnap = wb.parseUiConstructSnapshot({
      session_id: 'sess-wild',
      stage: 'live',
      ui_document: {
        schemaVersion: 1,
        id: 'sess-wild',
        capabilities: { capabilities: ['state.read'], reads: ['*'] },
        root: { id: 'root', tag: 'imp-stack' },
      },
    });
    assert.equal(wildSnap?.manifestError, 'E_CAPABILITY_DENIED');

    // Non-ui_construction Store nodes and invalid session IDs are ignored.
    assert.equal(wb.parseUiConstructSnapshot({ id: 'm1', tags: ['message'], body: { stage: 'shell' } }), null);
    assert.equal(wb.parseUiConstructSnapshot({ session_id: '../bad', stage: 'shell' }), null);
    assert.equal(wb.parseUiConstructSnapshot({ session_id: '__proto__', stage: 'shell' }), null);
  });

  it('2. stages shell -> skeleton -> controls -> live -> error in place, deduplicates/orders frames, never steals focus, and reacts to Store signals', async () => {
    const wb = await import('../construct_host.ts');
    const { createDispatcher } = await import('../../../../clients/web/core/dispatch.ts');
    const { createConfirmSeal, FIRST_PARTY_MANIFEST } = await import('../../../../clients/web/core/doors.ts');
    const { signal } = await import('../../../../clients/web/core/reactive.ts');

    const doc = new FakeDoc();
    const container = doc.body.appendChild(new FakeEl('div', doc));
    const composer = doc.body.appendChild(new FakeEl('textarea', doc));
    doc.activeElement = composer;

    const rowsSig = signal({
      items: [{ id: 't1', body: { title: 'Alpha' } }],
      completeness: 'complete' as const,
    });
    const offlineSig = signal(false);
    const syncSig = signal({
      storeId: 'default',
      phase: 'live' as const,
      lastSeq: 0,
      pendingCount: 0,
      conflictCount: 0,
      unknownCount: 0,
    });
    const state = {
      sync: syncSig,
      query: () => rowsSig,
      mutate: async () => ({ ok: true }),
      local: <T>(_s: 'transient' | 'persisted' | 'url', _k: string, fb: T) => signal(fb),
    };

    const seal = createConfirmSeal();
    const confirmPrompts: string[] = [];
    let confirmAnswer = true;
    seal.seal(async (intent) => {
      confirmPrompts.push(intent.title);
      return confirmAnswer;
    });
    const ac = new AbortController();
    const dispatcher = createDispatcher({ confirmSeal: seal, isOffline: () => offlineSig.peek() });
    const confirmTracker = wb.createDispatchConfirmTracker(dispatcher, ac.signal);
    const executed: Array<{ method: string; args: unknown; door: string; clientOpId: string }> = [];
    const persisted: unknown[] = [];
    const storage = makeMemoryStorage();

    const host = wb.createWorkbenchConstructHost({
      doc: doc as unknown as Document,
      container: container as unknown as HTMLElement,
      state: state as unknown as import('../../../../clients/web/core/mount.ts').UiState,
      dispatcher,
      signal: ac.signal,
      isOffline: () => offlineSig.peek(),
      offlineSignal: offlineSig,
      getStoreId: () => 'default',
      confirmTracker,
      confirm: (intent, sig) => seal.request(intent, sig),
      executeAction: async (input) => {
        executed.push({ method: input.method, args: input.args, door: input.door, clientOpId: input.clientOpId });
        return { ok: true, state: { ran: input.method } };
      },
      storage,
      dismissedStorageKey: 'imp.wb.v2:default:constructDismissed:default',
      onPersistSnapshot: (snap) => persisted.push(snap),
    });
    container.appendChild(host.element as unknown as FakeEl);
    const rootEl = host.element as unknown as FakeEl;

    // Baseline with 0 sessions: hidden, no container attribute, no cache write (even on empty authoritative snapshot).
    assert.equal(host.hydrateSnapshot([], { authoritative: true, source: 'snapshot' }), 0);
    assert.equal(host.isOpen(), false);
    assert.equal(rootEl.hidden, true);
    assert.equal(container.getAttribute('data-construct-mode'), null);
    assert.equal(persisted.length, 0);

    // Stage 1: shell via node.put (seq 10) + duplicate ui_construct SSE (seq 11).
    const shellBody = {
      session_id: 's1',
      stage: 'shell',
      title: 'Tasks <script>x</script>',
      status_text: 'Opening shell',
      target: 'split',
      updated_at: 100,
      ui_document: {
        schemaVersion: 1,
        id: 's1',
        title: 'Tasks <script>x</script>',
        root: {
          id: 'root',
          tag: 'imp-stack',
          skeleton: true,
          children: [{ id: 'stage-status', tag: 'imp-callout', skeleton: true, props: { title: 'Tasks', text: 'Opening shell' } }],
        },
      },
      ui_patches: [],
    };
    assert.equal(host.handleNode({ id: 's1', tags: ['ui_construction'], version: 1, body: shellBody }, { seq: 10 }), 'applied');
    assert.equal(host.handleEvent(shellBody, { seq: 11 }), 'duplicate');
    assert.equal(host.isOpen(), true);
    assert.equal(container.getAttribute('data-construct-mode'), 'split');
    assert.equal(doc.activeElement, composer, 'must never steal focus from active composer');
    const panel1 = rootEl.find((e) => e.getAttribute('data-session-id') === 's1' && e.getAttribute('role') === 'tabpanel')!;
    const box1 = panel1.find((e) => e.getAttribute('data-part') === 'doc-root')!;
    assert.equal(host.getSession('s1')?.mountCount, 1);
    assert.equal(host.getSession('s1')?.patchCount, 0);
    assert.equal(host.getSession('s1')?.trust, 'sandboxed');
    assert.equal(rootEl.find((e) => e.getAttribute('data-part') === 'title')?.textContent, 'Tasks <script>x</script>');
    assert.equal(rootEl.find((e) => e.tagName === 'SCRIPT'), undefined);
    assert.equal(panel1.find((e) => e.getAttribute('data-wb-text') === '1')?.textContent, 'Opening shell');

    // Stage 2: skeleton patches in place on the exact same mountBox & panel.
    const skelBody = {
      session_id: 's1',
      stage: 'skeleton',
      title: 'Tasks',
      status_text: 'Staging regions',
      target: 'split',
      updated_at: 101,
      ui_document: {
        schemaVersion: 1,
        id: 's1',
        title: 'Tasks',
        root: {
          id: 'root',
          tag: 'imp-stack',
          children: [
            { id: 'stage-status', tag: 'imp-callout', props: { title: 'Tasks', text: 'Staging regions' } },
            { id: 'stage-skel', tag: 'imp-skeleton', props: { variant: 'rect', lines: 2 } },
          ],
        },
      },
      ui_patches: [
        { op: 'doc.init', id: 's1', title: 'Tasks', rootId: 'root' },
        { op: 'node.upsert', node: { id: 'stage-status', tag: 'imp-callout', props: { title: 'Tasks', text: 'Staging regions' } } },
        { op: 'node.upsert', node: { id: 'stage-skel', tag: 'imp-skeleton', props: { variant: 'rect', lines: 2 } } },
        { op: 'node.upsert', node: { id: 'root', tag: 'imp-stack', childIds: ['stage-status', 'stage-skel'] } },
        { op: 'doc.commit' },
      ],
    };
    assert.equal(host.handleEvent(skelBody, { seq: 13 }), 'applied');
    assert.equal(panel1.find((e) => e.getAttribute('data-part') === 'doc-root'), box1);
    assert.equal(host.getSession('s1')?.mountCount, 1);
    assert.equal(host.getSession('s1')?.patchCount, 1);
    // Out-of-order replay of shell is stale; duplicate node.put of skeleton is duplicate.
    assert.equal(host.handleEvent(shellBody, { seq: 11 }), 'stale');
    assert.equal(host.handleNode({ id: 's1', tags: ['ui_construction'], version: 2, body: skelBody }, { seq: 12 }), 'duplicate');

    // Stage 3: controls patches in place.
    const ctrlBody = {
      session_id: 's1',
      stage: 'controls',
      title: 'Tasks',
      status_text: 'Affixing controls',
      target: 'split',
      updated_at: 102,
      ui_document: {
        schemaVersion: 1,
        id: 's1',
        title: 'Tasks',
        root: {
          id: 'root',
          tag: 'imp-stack',
          children: [
            { id: 'stage-status', tag: 'imp-callout', props: { title: 'Tasks', text: 'Affixing controls' } },
            { id: 'stage-ctrl', tag: 'imp-button', props: { label: 'Purge', door: 'one-way', disabled: true } },
          ],
        },
      },
      ui_patches: [
        { op: 'node.children', id: 'root', childIds: ['stage-status'] },
        { op: 'node.remove', id: 'stage-skel' },
        { op: 'node.upsert', node: { id: 'stage-ctrl', tag: 'imp-button', props: { label: 'Purge', door: 'one-way', disabled: true } } },
        { op: 'node.upsert', node: { id: 'root', tag: 'imp-stack', childIds: ['stage-status', 'stage-ctrl'] } },
        { op: 'doc.commit' },
      ],
    };
    assert.equal(host.handleEvent(ctrlBody, { seq: 15 }), 'applied');
    assert.equal(host.getSession('s1')?.mountCount, 1);
    assert.equal(host.getSession('s1')?.patchCount, 2);

    // Stage 4: live with scoped sandboxed capabilities, reactive query, and one-way DeclarativeCommand.call.
    const liveCaps = {
      capabilities: ['ui.read', 'state.read:task', 'plugin.action:demo.panel.purge'],
      reads: ['task'],
    };
    const purgeCmd = {
      id: 'act.purge',
      title: 'Purge',
      description: 'Purge completed tasks',
      door: 'one-way',
      capabilities: ['plugin.action:demo.panel.purge'],
      op: { call: { method: 'demo.panel.purge', args: { scope: 'done' } } },
      confirm: { title: 'Purge tasks?', summary: 'Removes done items.', actionLabel: 'Purge', tone: 'danger' },
    };
    const liveBody = {
      session_id: 's1',
      stage: 'live',
      title: 'Tasks',
      status_text: 'Live',
      target: 'split',
      updated_at: 103,
      saved_path: '/tmp/widgets/tasks.view.json',
      ui_document: {
        schemaVersion: 1,
        id: 's1',
        title: 'Tasks',
        capabilities: liveCaps,
        queries: { tasks: { kind: 'nodes', tags: ['task'], limit: 20 } },
        commands: [purgeCmd],
        root: {
          id: 'root',
          tag: 'imp-stack',
          children: [
            { id: 'cnt', tag: 'imp-kpi', props: { label: 'Count', value: { $fn: 'count', args: [{ $ref: 'query.tasks' }] } } },
            {
              id: 'lst',
              tag: 'imp-list',
              props: { 'empty-label': 'No tasks' },
              each: { source: { $ref: 'query.tasks' }, key: 'id', template: { id: 'lst-row', tag: 'imp-row', props: { title: { $ref: 'item.body.title' } } } },
            },
            { id: 'purge-btn', tag: 'imp-button', props: { label: 'Purge', door: 'one-way' }, on: { 'imp-action': { command: 'act.purge' } } },
          ],
        },
      },
      ui_patches: [
        { op: 'node.children', id: 'root', childIds: [] },
        { op: 'node.remove', id: 'stage-status' },
        { op: 'node.remove', id: 'stage-ctrl' },
        { op: 'doc.init', id: 's1', title: 'Tasks', rootId: 'root', capabilities: liveCaps },
        { op: 'query.set', name: 'tasks', spec: { kind: 'nodes', tags: ['task'], limit: 20 } },
        { op: 'command.upsert', command: purgeCmd },
        { op: 'node.upsert', node: { id: 'cnt', tag: 'imp-kpi', props: { label: 'Count', value: { $fn: 'count', args: [{ $ref: 'query.tasks' }] } } } },
        {
          op: 'node.upsert',
          node: {
            id: 'lst',
            tag: 'imp-list',
            props: { 'empty-label': 'No tasks' },
            each: { source: { $ref: 'query.tasks' }, key: 'id', template: { id: 'lst-row', tag: 'imp-row', props: { title: { $ref: 'item.body.title' } } } },
          },
        },
        { op: 'node.upsert', node: { id: 'purge-btn', tag: 'imp-button', props: { label: 'Purge', door: 'one-way' }, on: { 'imp-action': { command: 'act.purge' } } } },
        { op: 'node.upsert', node: { id: 'root', tag: 'imp-stack', childIds: ['cnt', 'lst', 'purge-btn'] } },
        { op: 'doc.commit' },
      ],
    };
    assert.equal(host.handleEvent(liveBody, { seq: 17 }), 'applied');
    // Same panel, zero duplicate panes, applied via applyPatch, strictly sandboxed manifest.
    assert.equal(rootEl.all().filter((e) => e.getAttribute('role') === 'tabpanel').length, 1);
    assert.equal(rootEl.find((e) => e.getAttribute('role') === 'tabpanel'), panel1);
    const s1Info = host.getSession('s1')!;
    assert.equal(s1Info.patchCount, 3);
    assert.notEqual(s1Info.capabilities, FIRST_PARTY_MANIFEST);
    assert.deepEqual(s1Info.capabilities.capabilities, liveCaps.capabilities);
    assert.equal(panel1.find((e) => e.getAttribute('data-node-id') === 'cnt')?.getAttribute('value'), '1');
    assert.equal(panel1.find((e) => e.getAttribute('data-node-id') === 'stage-ctrl'), undefined);
    assert.equal(rootEl.find((e) => e.getAttribute('data-part') === 'progress')?.hidden, true);
    assert.equal(doc.activeElement, composer);

    // Live 0-token Store signal update redraws mounted KPI + rows and re-hydrates button label.
    rowsSig.value = {
      items: [
        { id: 't1', body: { title: 'Alpha' } },
        { id: 't2', body: { title: 'Beta' } },
      ],
      completeness: 'complete',
    };
    assert.equal(panel1.find((e) => e.getAttribute('data-node-id') === 'cnt')?.getAttribute('value'), '2');
    assert.equal(panel1.all().filter((e) => e.tagName === 'IMP-ROW').length, 2);
    const purgeBtn = panel1.find((e) => e.getAttribute('data-node-id') === 'purge-btn')!;
    assert.equal(purgeBtn.find((e) => e.getAttribute('data-wb-label') === '1')?.textContent, 'Purge');

    // One-way DeclarativeCommand.call: cancel blocks execution; confirm prompts ONCE and executes.
    confirmAnswer = false;
    purgeBtn.emit('imp-action');
    await flush();
    assert.deepEqual(confirmPrompts, ['Purge tasks?']);
    assert.equal(executed.length, 0);

    confirmAnswer = true;
    purgeBtn.emit('imp-action');
    await flush();
    assert.deepEqual(confirmPrompts, ['Purge tasks?', 'Purge tasks?']);
    assert.equal(executed.length, 1);
    assert.equal(executed[0]?.method, 'demo.panel.purge');
    assert.deepEqual(executed[0]?.args, { scope: 'done' });

    // Offline disables one-way button and rejects dispatch with E_OFFLINE_ONE_WAY (0 calls, 0 prompts).
    offlineSig.value = true;
    assert.equal(purgeBtn.getAttribute('data-wb-offline-disabled'), 'true');
    assert.equal(purgeBtn.getAttribute('title'), 'Unavailable offline');
    purgeBtn.emit('imp-action');
    await flush();
    assert.equal(executed.length, 1);
    assert.equal(confirmPrompts.length, 2);
    assert.equal(rootEl.find((e) => e.getAttribute('data-part') === 'notice')?.getAttribute('data-last-error-code'), 'E_OFFLINE_ONE_WAY');
    offlineSig.value = false;
    assert.equal(purgeBtn.hasAttribute('disabled'), false);
    assert.equal(rootEl.find((e) => e.getAttribute('data-part') === 'notice')?.hidden, true);

    // Stage 5: error stops shimmer, renders <imp-state-card kind="error">, and clears stale live command.
    const errBody = {
      session_id: 's1',
      stage: 'error',
      title: 'Tasks',
      status_text: 'Source schema mismatch',
      target: 'split',
      updated_at: 104,
      ui_document: {
        schemaVersion: 1,
        id: 's1',
        title: 'Tasks',
        root: {
          id: 'root',
          tag: 'imp-stack',
          children: [{ id: 'stage-error', tag: 'imp-state-card', props: { kind: 'error', title: 'Tasks', description: 'Source schema mismatch' } }],
        },
      },
      ui_patches: [
        { op: 'node.children', id: 'root', childIds: [] },
        { op: 'node.remove', id: 'cnt' },
        { op: 'node.remove', id: 'lst' },
        { op: 'node.remove', id: 'purge-btn' },
        { op: 'node.upsert', node: { id: 'stage-error', tag: 'imp-state-card', props: { kind: 'error', title: 'Tasks', description: 'Source schema mismatch' } } },
        { op: 'node.upsert', node: { id: 'root', tag: 'imp-stack', childIds: ['stage-error'] } },
        { op: 'doc.error', code: 'E_CONSTRUCT_ERROR', message: 'Source schema mismatch' },
      ],
    };
    assert.equal(host.handleEvent(errBody, { seq: 19 }), 'applied');
    assert.equal(rootEl.getAttribute('data-stage'), 'error');
    assert.equal(rootEl.find((e) => e.getAttribute('data-part') === 'progress')?.hidden, true);
    const errCard = panel1.find((e) => e.tagName === 'IMP-STATE-CARD' && e.getAttribute('kind') === 'error');
    assert.ok(errCard);
    assert.equal(errCard.getAttribute('description'), 'Source schema mismatch');
    assert.equal(dispatcher.resolveCommand('act.purge', panel1 as unknown as Element), null);

    // Direct-to-live session with target='tab' mounts cleanly and toggles split/tab + dismiss/reopen.
    const directLive = {
      session_id: 's2',
      stage: 'live',
      title: 'Direct Tab',
      status_text: 'Live',
      target: 'tab',
      updated_at: 200,
      ui_document: {
        schemaVersion: 1,
        id: 's2',
        root: { id: 'root', tag: 'imp-markdown', props: { markdown: '## Hello' } },
      },
    };
    assert.equal(host.handleEvent(directLive, { seq: 20 }), 'applied');
    assert.equal(host.activeSessionId(), 's2');
    assert.equal(host.activeTarget(), 'tab');
    assert.equal(container.getAttribute('data-construct-mode'), 'tab');
    assert.equal(rootEl.find((e) => e.getAttribute('data-part') === 'tabs')?.hidden, false);
    assert.equal(rootEl.find((e) => e.tagName === 'IMP-MARKDOWN')?.src, '## Hello');

    // node.put read-through ahead of delayed earlier ui.construct SSE must not regress stage.
    const s3Live = {
      session_id: 's3',
      stage: 'live',
      title: 'Race',
      updated_at: 300,
      ui_document: { schemaVersion: 1, id: 's3', root: { id: 'root', tag: 'imp-stack' } },
    };
    const s3Shell = {
      session_id: 's3',
      stage: 'shell',
      title: 'Race',
      updated_at: 300,
      ui_document: { schemaVersion: 1, id: 's3', root: { id: 'root', tag: 'imp-stack' } },
    };
    assert.equal(host.handleNode({ id: 's3', tags: ['ui_construction'], version: 2, body: s3Live }, { seq: 30 }), 'applied');
    assert.equal(host.handleEvent(s3Shell, { seq: 31 }), 'stale');
    assert.equal(host.getSession('s3')?.stage, 'live');

    // Dismiss persists in storage (compact digest), survives offline cache reload, and re-opens on a newer update.
    assert.equal(host.dismiss('s2'), true);
    assert.equal(host.getSession('s2')?.dismissed, true);
    const cachedSnap = host.serializeForCache();
    assert.ok(cachedSnap.some((n) => n['id'] === 's2'));
    const reloadDoc = new FakeDoc();
    const reloadAc = new AbortController();
    const reloadHost = wb.createWorkbenchConstructHost({
      doc: reloadDoc as unknown as Document,
      state: state as unknown as import('../../../../clients/web/core/mount.ts').UiState,
      dispatcher,
      signal: reloadAc.signal,
      isOffline: () => true,
      getStoreId: () => 'default',
      executeAction: async () => { throw new Error('must not execute offline'); },
      storage,
      dismissedStorageKey: 'imp.wb.v2:default:constructDismissed:default',
    });
    assert.equal(reloadHost.hydrateSnapshot({ ui_constructions: cachedSnap }, { source: 'cache' }), 3);
    assert.equal(reloadHost.isOpen(), true);
    assert.equal(reloadHost.getSession('s2')?.dismissed, true);
    assert.equal(reloadHost.activeSessionId(), 's3');
    reloadAc.abort();
    // Authoritative snapshot with unchanged sessions re-persists (e.g. after schema_changed cache clear).
    const beforeRehydrate = persisted.length;
    assert.equal(host.hydrateSnapshot({ ui_constructions: cachedSnap }, { authoritative: true, source: 'snapshot' }), 0);
    assert.equal(persisted.length, beforeRehydrate + 1);
    assert.equal(host.handleEvent({ ...directLive, updated_at: 201, status_text: 'Updated' }, { seq: 35 }), 'applied');
    assert.equal(host.getSession('s2')?.dismissed, false);
    assert.equal(host.activeSessionId(), 's2');

    // Foreign store_id is ignored.
    assert.equal(host.handleEvent({ ...directLive, session_id: 's-other', store_id: 'secondary' }), 'ignored');

    ac.abort();
    assert.equal(container.getAttribute('data-construct-mode'), null);
  });

  it('3. hydrates /api/state ui_constructions, fetchBootstrap Snapshot, SSE ui_construct, callAction HTTP, and mode:spec WidgetRegistry wrapper', async () => {
    const [wbIndex, ch] = await Promise.all([import('../index.ts'), import('../construct_host.ts')]);
    const wb = { ...wbIndex, ...ch };
    const { createImpClient } = await import('../../../../clients/web/core/host/client.ts');
    const { createDispatcher } = await import('../../../../clients/web/core/dispatch.ts');
    const { createConfirmSeal } = await import('../../../../clients/web/core/doors.ts');
    const { signal } = await import('../../../../clients/web/core/reactive.ts');
    const { createWidgetRegistry } = await import('../../../../clients/web/core/widgets.ts');

    // parsePluginActionTarget + callPluginWidgetActionHttp.
    assert.deepEqual(wb.parsePluginActionTarget('live_svc.live-panel.ping'), {
      plugin: 'live_svc',
      kind: 'live-panel',
      action: 'ping',
    });
    assert.deepEqual(wb.parsePluginActionTarget('panel.ping', 'my_plug.panel', (p) => (p === 'my_plug' ? 'my-plug' : undefined)), {
      plugin: 'my-plug',
      kind: 'panel',
      action: 'ping',
    });
    assert.equal(wb.parsePluginActionTarget('bare.ping'), null);
    assert.equal(wb.parsePluginActionTarget('__proto__.a.b'), null);

    const calls: Array<{ url: string; method: string; body: string }> = [];
    const sseListeners = new Map<string, Array<(ev: MessageEvent) => void>>();
    const client = createImpClient({
      baseUrl: '/imp',
      fetch: async (url, init) => {
        const u = String(url);
        const body = typeof init?.body === 'string' ? init.body : '';
        calls.push({ url: u, method: init?.method ?? 'GET', body });
        if (u.endsWith('/api/read')) {
          return new Response(JSON.stringify({
            Snapshot: {
              results: [
                { Nodes: [] },
                { Nodes: [{ id: 'c1', tags: ['ui_construction'], version: 3, updated_at: 500, body: { session_id: 'c1', stage: 'live', title: 'Boot', updated_at: 500, ui_document: { schemaVersion: 1, id: 'c1', root: { id: 'root', tag: 'imp-stack' } } } }] },
              ],
            },
          }), { status: 200, headers: { 'content-type': 'application/json', 'x-imp-store-seq': '42' } });
        }
        if (u.endsWith('/api/state')) {
          return new Response(JSON.stringify({
            ui_constructions: [{ id: 'c2', tags: ['ui_construction'], version: 1, body: { session_id: 'c2', stage: 'live', title: 'FromState', updated_at: 600, ui_document: { schemaVersion: 1, id: 'c2', root: { id: 'root', tag: 'imp-stack' } } } }],
          }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        if (u.includes('/api/plugins/widgets/live_svc/live-panel/action')) {
          return new Response(JSON.stringify({ ok: true, state: { echoed: true } }), { status: 200, headers: { 'content-type': 'application/json' } });
        }
        return new Response('not found', { status: 404 });
      },
      createEventSource: () => ({
        onopen: null,
        onerror: null,
        addEventListener(type, fn) {
          const arr = sseListeners.get(type) ?? [];
          arr.push(fn);
          sseListeners.set(type, arr);
        },
        close() {},
      }),
    });

    const backend = wb.createHttpWorkbenchBackend(client);
    const boot = await backend.fetchBootstrap({ includeMessages: false });
    assert.equal(boot.uiConstructions?.length, 1);
    const readReq = JSON.parse(calls[0]!.body) as { Snapshot: { reads: unknown[] } };
    assert.deepEqual(readReq.Snapshot.reads, [
      { Nodes: { tags: ['actor', 'agent'] } },
      { Nodes: { tags: ['ui_construction'], limit: 50 } },
    ]);
    assert.equal(calls.some((c) => c.url.includes('/api/state')), false, 'fetchBootstrap must not hit /api/state');

    const fromState = await backend.fetchUiConstructions!({ storeId: 'default', signal: new AbortController().signal });
    assert.equal(fromState.length, 1);

    // Named SSE `ui_construct` frame parsing (including cursor-vector lastEventId).
    const seenEvents: Array<{ kind?: string; seq?: number; payload?: unknown }> = [];
    const sseAc = new AbortController();
    backend.subscribeEvents({ onOpen() {}, onError() {}, onEvent: (e) => seenEvents.push(e) }, sseAc.signal);
    for (const fn of sseListeners.get('ui_construct') ?? []) {
      fn({ data: JSON.stringify({ session_id: 'c3', stage: 'shell', store_id: 'default' }), lastEventId: 'default.uid1.77@2' } as MessageEvent);
    }
    assert.equal(seenEvents.length, 1);
    assert.equal(seenEvents[0]?.kind, 'ui_construct');
    assert.equal(seenEvents[0]?.seq, 77);
    sseAc.abort();

    // Direct createDeclarativeCallAction enforces cap, taint, offline, and sealed confirm.
    let offline = false;
    let tainted = false;
    let directConfirms = 0;
    const directCall = wb.createDeclarativeCallAction({
      scopeId: 'pane:test',
      trust: 'sandboxed',
      getManifest: () => ({ capabilities: ['plugin.action:live_svc.live-panel.ping'], ...(tainted ? { tainted: true } : {}) }),
      isOffline: () => offline,
      getStoreId: () => 'default',
      confirm: async () => { directConfirms += 1; return true; },
      execute: (input) => wb.callPluginWidgetActionHttp(client, input),
    });
    await assert.rejects(
      () => directCall({ clientOpId: 'op-1', commandId: 'a.b', method: 'live_svc.live-panel.other', args: {}, door: 'two-way' }),
      (e: { code?: string }) => e.code === 'E_CAPABILITY_DENIED',
    );
    tainted = true;
    await assert.rejects(
      () => directCall({ clientOpId: 'op-2', commandId: 'a.b', method: 'live_svc.live-panel.ping', args: {}, door: 'read' }),
      (e: { code?: string }) => e.code === 'E_TAINT_BLOCKED',
    );
    tainted = false;
    offline = true;
    const beforeOff = calls.length;
    await assert.rejects(
      () => directCall({ clientOpId: 'op-3', commandId: 'a.b', method: 'live_svc.live-panel.ping', args: {}, door: 'one-way' }),
      (e: { code?: string }) => e.code === 'E_OFFLINE_ONE_WAY',
    );
    assert.equal(calls.length, beforeOff);
    offline = false;
    const okRes = await directCall({ clientOpId: 'op-4', commandId: 'a.b', method: 'live_svc.live-panel.ping', args: { k: 1 }, door: 'one-way' });
    assert.deepEqual(okRes, { ok: true, state: { echoed: true } });
    assert.equal(directConfirms, 1);
    const lastCall = calls[calls.length - 1]!;
    assert.equal(lastCall.url, '/imp/api/plugins/widgets/live_svc/live-panel/action');
    assert.deepEqual(JSON.parse(lastCall.body), { action: 'ping', payload: { k: 1 }, client_op_id: 'op-4' });

    // wrapWidgetRegistryWithDeclarativeHost wires callAction onto mode: 'spec' blocks (imp.doc@1/imp.view@1).
    const doc = new FakeDoc();
    const hostEl = doc.body.appendChild(new FakeEl('div', doc));
    const ac = new AbortController();
    const seal = createConfirmSeal();
    let specConfirms = 0;
    seal.seal(async () => { specConfirms += 1; return true; });
    const disp = createDispatcher({ confirmSeal: seal, isOffline: () => offline });
    const tracker = wb.createDispatchConfirmTracker(disp, ac.signal);
    const uiState = {
      mutate: async () => ({ ok: true }),
      local: <T>(_s: 'transient' | 'persisted' | 'url', _k: string, fb: T) => signal(fb),
    } as unknown as import('../../../../clients/web/core/mount.ts').UiState;
    const theme = signal({
      id: 'warm-paper', scheme: 'light' as const, contrast: 'normal' as const,
      density: 1, textScale: 1, motionScale: 1, reducedMotion: false, forcedColors: false,
    });
    const reg = wb.wrapWidgetRegistryWithDeclarativeHost(
      createWidgetRegistry({ state: uiState, theme, dispatcher: disp }),
      {
        state: uiState,
        dispatcher: disp,
        isOffline: () => offline,
        getStoreId: () => 'default',
        confirmTracker: tracker,
        confirm: (intent, sig) => seal.request(intent, sig),
        executeAction: (input) => wb.callPluginWidgetActionHttp(client, input),
      },
    );
    const regAc = new AbortController();
    reg.register({
      schemaVersion: 1,
      kind: 'live_svc.live-panel',
      title: 'Live Spec',
      mode: 'spec',
      capabilities: { capabilities: ['ui.read', 'plugin.action:live_svc.live-panel.ping'] },
      spec: {
        schemaVersion: 1,
        id: 'live_svc.live-panel',
        capabilities: { capabilities: ['ui.read', 'plugin.action:live_svc.live-panel.ping'] },
        commands: [{
          id: 'live_svc.ping',
          title: 'Ping',
          description: 'Ping plugin',
          door: 'one-way',
          capabilities: ['plugin.action:live_svc.live-panel.ping'],
          op: { call: { method: 'live_svc.live-panel.ping', args: { from: 'spec' } } },
          confirm: { title: 'Ping?', summary: 'Calls live_svc', actionLabel: 'Ping', tone: 'warn' },
        }],
        root: { id: 'root', tag: 'imp-button', props: { label: 'Ping', door: 'one-way' }, on: { 'imp-action': { command: 'live_svc.ping' } } },
      },
    }, { trust: 'sandboxed', allowFirstParty: false, signal: regAc.signal });

    const mw = await reg.mount({ kind: 'live_svc.live-panel', paneId: 'pane:spec', root: hostEl as unknown as HTMLElement, signal: ac.signal });
    assert.equal(mw.trust, 'sandboxed');
    const btn = hostEl.find((e) => e.tagName === 'IMP-BUTTON')!;
    btn.emit('imp-action');
    await flush();
    assert.equal(specConfirms, 1);
    assert.deepEqual(JSON.parse(calls[calls.length - 1]!.body).payload, { from: 'spec' });

    // Dynamic setTainted(true) blocks subsequent calls; aborting registration signal unmounts cleanly.
    mw.setTainted(true);
    assert.equal(hostEl.getAttribute('data-tainted'), 'true');
    const beforeTaint = calls.length;
    btn.emit('imp-action');
    await flush();
    assert.equal(calls.length, beforeTaint);
    regAc.abort();
    assert.equal(hostEl.children.length, 0);
    ac.abort();

    // Centralized workbench UI fallback pack, cold-boot lazy exclusion, & chat-feed exclusion sanity.
    const packRs = readFileSync(
      resolve(WB_UI, '..', '..', '..', 'clients', 'web', 'embedded_assets', 'src', 'plugins', 'workbench.rs'),
      'utf8',
    );
    assert.ok(
      packRs.includes('"ui/dist/construct_host.js"') &&
        packRs.includes('include_bytes!("../../../../../packages/workbench/ui/dist/construct_host.js")'),
    );
    const collectStatic = (seed: string): Set<string> => {
      const seen = new Set<string>([seed]);
      const q = [seed];
      while (q.length > 0) {
        const cur = q.shift()!;
        const txt = readFileSync(resolve(WB_UI, 'dist', cur), 'utf8');
        for (const m of txt.matchAll(/^(?:import|export)\s+(?:[^;\n]*?\s+from\s+)?['"]\.\/([^'"]+\.js)['"]/gm)) {
          if (!seen.has(m[1]!)) { seen.add(m[1]!); q.push(m[1]!); }
        }
      }
      return seen;
    };
    for (const seed of ['boot.js', 'index.js']) {
      const closure = collectStatic(seed);
      assert.equal(closure.has('construct_host.js'), false, `construct_host.js must stay lazy from ${seed}`);
      assert.equal(closure.has('approvals.js'), false, `approvals.js must stay lazy from ${seed}`);
    }
    const graphTs = readFileSync(resolve(REPO_ROOT, 'packages/swarm/ui/graph.ts'), 'utf8');
    assert.ok(graphTs.includes("'ui_construction'"));
  });

  it('4. wires sticky <imp-section> opt-in, live UiPatch re-application, sticky="false" opt-out, compact inline/glance skip, and clean disposal', async () => {
    const wb = await import('../construct_host.ts');
    const { createDispatcher } = await import('../../../../clients/web/core/dispatch.ts');
    const { createConfirmSeal } = await import('../../../../clients/web/core/doors.ts');
    const { signal } = await import('../../../../clients/web/core/reactive.ts');
    const doc = new FakeDoc();
    const container = doc.body.appendChild(new FakeEl('div', doc));
    const ac = new AbortController();
    const offlineSig = signal(false);
    const uiState = {
      sync: signal({
        storeId: 'default',
        phase: 'live' as const,
        lastSeq: 0,
        pendingCount: 0,
        conflictCount: 0,
        unknownCount: 0,
      }),
      query: () => signal({ items: [], completeness: 'complete' as const }),
      mutate: async () => ({ ok: true }),
      local: <T>(_s: 'transient' | 'persisted' | 'url', _k: string, fb: T) => signal(fb),
    };
    const disp = createDispatcher({ confirmSeal: createConfirmSeal(), isOffline: () => false });
    const host = wb.createWorkbenchConstructHost({
      doc: doc as unknown as Document,
      container: container as unknown as HTMLElement,
      state: uiState as unknown as import('../../../../clients/web/core/mount.ts').UiState,
      dispatcher: disp,
      isOffline: () => false,
      offlineSignal: offlineSig,
      getStoreId: () => 'default',
      executeAction: async () => ({ ok: true, value: null }),
      signal: ac.signal,
    });
    container.appendChild(host.element as unknown as FakeEl);

    const secDoc = {
      schemaVersion: 1,
      id: 'sec-doc',
      capabilities: { capabilities: ['ui.read'] },
      root: {
        id: 'root',
        tag: 'imp-stack',
        children: [
          { id: 'sec-a', tag: 'imp-section', props: { title: 'Overview', open: true }, children: [{ id: 'a1', tag: 'imp-callout', props: { text: 'Alpha' } }] },
          { id: 'sec-b', tag: 'imp-section', props: { title: 'Opted Out', open: true, sticky: false }, children: [{ id: 'b1', tag: 'imp-callout', props: { text: 'Beta' } }] },
        ],
      },
    };
    assert.equal(
      host.handleNode({
        id: 'ui-sec-1',
        tags: ['ui_construction'],
        version: 1,
        body: {
          session_id: 'sess-sticky',
          title: 'Sticky Sections',
          stage: 'skeleton',
          target: 'split',
          updated_at: 1000,
          ui_document: secDoc,
          ui_patches: [],
        },
      }, { source: 'sse', seq: 1 }),
      'applied',
    );

    const bodyEl = (host.element as unknown as FakeEl).find((e) => e.getAttribute('data-part') === 'body')!;
    const findSec = (nid: string): FakeEl | null =>
      bodyEl.find((e) => e.tagName === 'IMP-SECTION' && e.getAttribute('data-node-id') === nid) ?? null;
    assert.equal(findSec('sec-a')?.hasAttribute('sticky'), true, 'default <imp-section> opts into sticky');
    assert.equal(findSec('sec-b')?.hasAttribute('sticky'), false, 'explicit sticky:false opt-out is preserved');
    assert.ok((bodyEl.listeners.get('scroll')?.size ?? 0) >= 1, 'attachStickySections registers scroll listener on construct body');

    // Live UiPatch advances skeleton -> live and adds a new section + toggles sec-a to sticky:false.
    const liveDoc = {
      ...secDoc,
      root: {
        ...secDoc.root,
        children: [
          { id: 'sec-a', tag: 'imp-section', props: { title: 'Overview', open: true, sticky: false }, children: [{ id: 'a1', tag: 'imp-callout', props: { text: 'Alpha' } }] },
          { id: 'sec-b', tag: 'imp-section', props: { title: 'Opted Out', open: true, sticky: false }, children: [{ id: 'b1', tag: 'imp-callout', props: { text: 'Beta' } }] },
          { id: 'sec-c', tag: 'imp-section', props: { title: 'Metrics', open: true }, children: [{ id: 'c1', tag: 'imp-callout', props: { text: 'Gamma' } }] },
        ],
      },
    };
    assert.equal(
      host.handleNode({
        id: 'ui-sec-1',
        tags: ['ui_construction'],
        version: 2,
        body: {
          session_id: 'sess-sticky',
          title: 'Sticky Sections',
          stage: 'live',
          target: 'split',
          updated_at: 2000,
          ui_document: liveDoc,
          ui_patches: [
            { op: 'node.props', id: 'sec-a', props: { sticky: false } },
            { op: 'node.upsert', node: { id: 'sec-c', tag: 'imp-section', props: { title: 'Metrics', open: true }, childIds: ['c1'] } },
            { op: 'node.upsert', node: { id: 'c1', tag: 'imp-callout', props: { text: 'Gamma' } } },
            { op: 'node.children', id: 'root', childIds: ['sec-a', 'sec-b', 'sec-c'] },
            { op: 'doc.commit' },
          ],
        },
      }, { source: 'sse', seq: 2 }),
      'applied',
    );

    assert.equal(findSec('sec-a')?.hasAttribute('sticky'), false, 'patched sticky:false removes sticky from sec-a');
    assert.equal(findSec('sec-c')?.hasAttribute('sticky'), true, 'patched-in <imp-section> receives sticky');
    assert.equal(findSec('sec-b')?.hasAttribute('sticky'), false, 'sticky:false remains non-sticky after patch');

    // node.upsert replacing sec-b without sticky:false clears the stale opt-out and re-enables sticky.
    const reEnabledDoc = {
      ...liveDoc,
      root: {
        ...liveDoc.root,
        children: [
          liveDoc.root.children[0]!,
          { id: 'sec-b', tag: 'imp-section', props: { title: 'Opted Back In', open: true }, children: [{ id: 'b1', tag: 'imp-callout', props: { text: 'Beta' } }] },
          liveDoc.root.children[2]!,
        ],
      },
    };
    assert.equal(
      host.handleNode({
        id: 'ui-sec-1',
        tags: ['ui_construction'],
        version: 3,
        body: {
          session_id: 'sess-sticky',
          title: 'Sticky Sections',
          stage: 'live',
          target: 'split',
          updated_at: 3000,
          ui_document: reEnabledDoc,
          ui_patches: [
            { op: 'node.upsert', node: { id: 'sec-b', tag: 'imp-section', props: { title: 'Opted Back In', open: true }, childIds: ['b1'] } },
            { op: 'doc.commit' },
          ],
        },
      }, { source: 'sse', seq: 3 }),
      'applied',
    );
    assert.equal(findSec('sec-b')?.hasAttribute('sticky'), true, 'node.upsert without sticky:false clears prior opt-out');

    // Compact inline/glance mounts skip sticky opt-in completely.
    for (const surface of ['inline', 'glance'] as const) {
      const compactWrap = doc.createElement('div');
      compactWrap.setAttribute('data-surface', surface);
      const compactBox = doc.createElement('div');
      const compactSec = doc.createElement('imp-section');
      compactBox.appendChild(compactSec);
      compactWrap.appendChild(compactBox);
      assert.equal(wb.enableConstructStickySections(compactBox as unknown as HTMLElement), false, `${surface} skips sticky`);
      assert.equal(compactSec.hasAttribute('sticky'), false, `${surface} leaves <imp-section> unstuck`);
    }

    // Disposing the host tears down sticky listeners with zero leaks.
    host.dispose();
    ac.abort();
    assert.equal(bodyEl.listeners.get('scroll')?.size ?? 0, 0, 'scroll listener cleaned up on dispose');
  });
});
