// Unit regression tests for task-497:
// frame-0 pending attachment send ordering (dispatch before prepare resolves)
// and cold pre-upgrade omnibox_bar Enter preservation.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, extname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';

const TEST_DIR = dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = resolve(TEST_DIR, '../../../..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme' || specifier === '@imp/theme/index.js') {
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

const { createDispatcher } = await import('../../../../clients/web/core/dispatch.ts');
const { signal } = await import('../../../../clients/web/core/reactive.ts');
const { createState } = await import('../../../../clients/web/core/state.ts');
const { createMemoryTransport } = await import('../../../../clients/web/core/transports/memory.ts');

describe('task-497: dispatcher prepare hook & frame-0 attachment send ordering', () => {
  it('invokes command handler synchronously BEFORE awaiting ctx.prepare() so pending rows mount on frame 0', async () => {
    const ac = new AbortController();
    const disp = createDispatcher({ signal: ac.signal });
    const events: string[] = [];
    let releasePrepare!: () => void;
    const prepareGate = new Promise<void>((r) => { releasePrepare = r; });

    disp.registerCommand(null, {
      id: 'swarm.message.send',
      title: 'Send message',
      description: 'Test send command',
      door: 'two-way',
      capabilities: [],
      run: async (_args, ctx) => {
        events.push('pending-mounted-sync');
        if (ctx.prepare) await ctx.prepare();
        events.push('outbox-submitted');
        return { ok: true, status: 'queued' };
      },
    }, ac.signal);

    const pending = disp.dispatch('swarm.message.send', { body: 'with photo' }, {
      source: 'omnibox',
      prepare: async () => {
        events.push('prepare-started');
        await prepareGate;
        events.push('prepare-finished');
      },
    });

    // Synchronously on frame 0 (before prepare resolves), the command handler has already run.
    assert.deepEqual(events, ['pending-mounted-sync', 'prepare-started']);
    releasePrepare();
    const res = await pending;
    assert.equal(res.ok, true);
    assert.deepEqual(events, [
      'pending-mounted-sync',
      'prepare-started',
      'prepare-finished',
      'outbox-submitted',
    ]);
    ac.abort();
  });

  it('propagates ctx.prepare() failure cleanly so omnibox restores draft & attachments', async () => {
    const ac = new AbortController();
    const disp = createDispatcher({ signal: ac.signal });
    let rolledBack = false;

    disp.registerCommand(null, {
      id: 'swarm.message.send',
      title: 'Send message',
      description: 'Test send command',
      door: 'two-way',
      capabilities: [],
      run: async (_args, ctx) => {
        try {
          if (ctx.prepare) await ctx.prepare();
        } catch (err) {
          rolledBack = true;
          throw err;
        }
        return { ok: true };
      },
    }, ac.signal);

    const res = await disp.dispatch('swarm.message.send', { body: 'fail att' }, {
      source: 'omnibox',
      prepare: async () => {
        throw new Error('blob pin failed');
      },
    });

    assert.equal(res.ok, false);
    assert.equal(rolledBack, true);
    assert.match(res.message, /blob pin failed/);
    ac.abort();
  });

  it('cold pre-upgrade omnibox_bar keeps text visibly in composer and kicks ensureComposer on Enter', async () => {
    const barMod = await import('../omnibox_bar.ts');
    const ac = new AbortController();
    const state = createState({
      storeId: 'default',
      transport: createMemoryTransport({ storeId: 'default' }),
      storage: null,
      channelFactory: null,
      url: null,
      signal: ac.signal,
    });
    const listeners = new Map<string, Array<(e: unknown) => void>>();
    let defaultPrevented = false;
    let composerEnsureCalls = 0;

    class MiniEl {
      tagName: string;
      id = '';
      className = '';
      dataset: Record<string, string> = {};
      children: MiniEl[] = [];
      parentElement: MiniEl | null = null;
      value = '';
      mode = '';
      placeholder = '';
      target: unknown = null;
      providers: unknown[] = [];
      hidden = false;
      title = '';
      attrs = new Map<string, string>();
      ownerDocument: unknown;
      inputElement: { value: string; focus: () => void; selectionStart: number; selectionEnd: number } | null = null;
      constructor(tag: string, doc: unknown) {
        this.tagName = tag.toUpperCase();
        this.ownerDocument = doc;
      }
      append(...els: MiniEl[]) { for (const el of els) { el.parentElement = this; this.children.push(el); } }
      replaceChildren(...els: MiniEl[]) { this.children = []; this.append(...els); }
      setAttribute(k: string, v: string) { this.attrs.set(k, v); }
      getAttribute(k: string) { return this.attrs.get(k) ?? null; }
      querySelector() { return null; }
      addEventListener(ev: string, fn: (e: unknown) => void) {
        const arr = listeners.get(`${this.tagName}:${ev}`) ?? [];
        arr.push(fn);
        listeners.set(`${this.tagName}:${ev}`, arr);
      }
      dispatchEvent(ev: { type: string; detail?: unknown; preventDefault?: () => void }) {
        for (const fn of listeners.get(`${this.tagName}:${ev.type}`) ?? []) fn(ev);
        return !defaultPrevented;
      }
    }

    const fakeDoc = {
      activeElement: null,
      createElement: (tag: string) => new MiniEl(tag, fakeDoc),
      addEventListener: () => {},
      removeEventListener: () => {},
    };
    const host = new MiniEl('div', fakeDoc);

    const mounted = barMod.mountLazyWorkbenchOmnibox(host as unknown as HTMLElement, {
      view: signal('chat'),
      thread: signal(''),
      chipDismissed: signal(false),
      drafts: { get: () => null, set: () => {}, clear: () => {}, list: () => [], has: () => false } as never,
      dispatcher: createDispatcher({ signal: ac.signal }),
      keyEngine: { register: () => () => {}, setContext: () => {} } as never,
      state,
      slashAliases: [],
      composer: signal(null),
      composerPending: signal(true),
      ensureComposer: async () => {
        composerEnsureCalls += 1;
        return true;
      },
      getMentionCandidates: () => [],
      extraProviders: signal([]),
      uploadAttachment: async () => { throw new Error('unused'); },
      signal: ac.signal,
    });

    const box = mounted.element as unknown as MiniEl;
    box.value = 'cold enter message';
    box.dispatchEvent({
      type: 'imp-action',
      detail: { id: 'submit', value: 'cold enter message' },
      preventDefault: () => { defaultPrevented = true; },
    });

    assert.equal(defaultPrevented, true, 'pre-upgrade submit must prevent default clear until upgraded');
    assert.equal(box.value, 'cold enter message', 'text stays visibly in composer until real omnibox mounts pending row');
    assert.equal(composerEnsureCalls, 1, 'pre-upgrade submit kicks ensureComposer when composerPending is true');
    ac.abort();
  });
});
