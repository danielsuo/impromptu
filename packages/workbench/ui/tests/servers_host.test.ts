// Node unit tests for `servers_host.ts`: frame geometry, and when the native view is moved, hidden or closed.
// `servers_host_cdp.test.ts` covers the same host in a real browser.

import assert from 'node:assert/strict';
import { existsSync } from 'node:fs';
import { registerHooks } from 'node:module';
import { dirname, resolve } from 'node:path';
import { describe, it } from 'node:test';
import { fileURLToPath, pathToFileURL } from 'node:url';
import type { PlatformAdapter, SwitcherFrameSpec } from '@imp/core/host/platform';

const WB_UI = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const REPO_ROOT = resolve(WB_UI, '..', '..', '..');

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (specifier === '@imp/theme') {
      return nextResolve(pathToFileURL(resolve(REPO_ROOT, 'clients/web/theme/index.ts')).href, context);
    }
    if (specifier.startsWith('.') && !specifier.endsWith('.ts') && context.parentURL?.startsWith('file:')) {
      const candidate = resolve(dirname(fileURLToPath(context.parentURL)), `${specifier.replace(/\.js$/, '')}.ts`);
      if (existsSync(candidate)) return nextResolve(pathToFileURL(candidate).href, context);
    }
    return nextResolve(specifier, context);
  },
});

const { SERVERS_HOST_CLASS, mountServersHost, resolveServersFrame } = await import('../servers_host.ts');

type Switcher = NonNullable<PlatformAdapter['switcher']>;

const settle = (): Promise<void> => new Promise((done) => setImmediate(done));

/** Just enough DOM for the host: one box, overlays by `open`, and observers fired by hand. */
function setup(opts: { readonly accept?: (spec: SwitcherFrameSpec) => Promise<boolean> } = {}) {
  let rect = { left: 10, top: 20, right: 310, bottom: 420 };
  let overlays: object[] = [];
  let attached = false;
  let observing = 0;
  let fireMutation = (): void => {};
  let frameCallback: (() => void) | null = null;
  let dismiss: (() => void) | null = null;
  const innerOverlay = {};
  const host = {
    className: '',
    setAttribute: () => {},
    remove: () => { attached = false; },
    getBoundingClientRect: () => rect,
  };
  class Observer {
    constructor(callback: () => void) { fireMutation = callback; }
    observe(): void { observing++; }
    disconnect(): void { observing--; }
  }
  const win = Object.assign(new EventTarget(), {
    visualViewport: new EventTarget(),
    ResizeObserver: Observer,
    MutationObserver: Observer,
    requestAnimationFrame: (callback: () => void) => { frameCallback = callback; return 1; },
    cancelAnimationFrame: () => { frameCallback = null; },
  });
  const container = {
    ownerDocument: {
      defaultView: win,
      documentElement: {},
      createElement: () => host,
      querySelectorAll: () => overlays,
    },
    appendChild: () => { attached = true; },
    contains: (el: object) => el === innerOverlay,
  };
  const frames: SwitcherFrameSpec[] = [];
  const actions: string[] = [];
  const closed: string[] = [];
  const switcher = {
    setFrame: (spec: SwitcherFrameSpec) => {
      frames.push(spec);
      return opts.accept?.(spec) ?? Promise.resolve(true);
    },
    action: (action: string) => { actions.push(action); return Promise.resolve(true); },
    onDismiss: (fn: () => void) => { dismiss = fn; return () => { dismiss = null; }; },
  };
  const unmount = mountServersHost({
    container: container as unknown as HTMLElement,
    switcher: switcher as unknown as Switcher,
    onClose: (reason) => { closed.push(reason); },
  });
  return {
    actions, closed, frames, host, innerOverlay, unmount, win,
    isAttached: () => attached,
    observing: () => observing,
    dismiss: () => dismiss?.(),
    hasFrameRequest: () => frameCallback !== null,
    moveTo(next: typeof rect) { rect = next; },
    runFrame() { const callback = frameCallback; frameCallback = null; callback?.(); },
    setOverlays(next: object[]) { overlays = next; fireMutation(); },
  };
}

describe('resolveServersFrame', () => {
  const theme = { id: 'imp', scheme: 'dark', background: '#101010' } as const;

  it('reports the box with the theme', () => {
    assert.deepEqual(resolveServersFrame({ left: 10, top: 20, right: 110, bottom: 220 }, false, theme), {
      visible: true, x: 10, y: 20, width: 100, height: 200, theme: 'imp', scheme: 'dark', backgroundColor: '#101010',
    });
  });

  it('clips a box that starts off screen and omits an unknown background', () => {
    assert.deepEqual(
      resolveServersFrame({ left: -10, top: -20, right: 90, bottom: 80 }, false, { id: 'imp', scheme: 'light' }),
      { visible: true, x: 0, y: 0, width: 90, height: 80, theme: 'imp', scheme: 'light' },
    );
  });

  it('hides a covered, collapsed or off-screen box', () => {
    const box = { left: 0, top: 0, right: 100, bottom: 100 };
    assert.deepEqual(resolveServersFrame(box, true, theme), { visible: false });
    assert.deepEqual(resolveServersFrame({ ...box, right: 0.5 }, false, theme), { visible: false });
    assert.deepEqual(resolveServersFrame({ ...box, bottom: -5 }, false, theme), { visible: false });
    assert.deepEqual(resolveServersFrame({ ...box, right: Number.NaN }, false, theme), { visible: false });
  });
});

describe('mountServersHost', () => {
  it('shows the native view on the box, then follows moves once per animation frame', async () => {
    const t = setup();
    await settle();
    assert.equal(t.host.className, SERVERS_HOST_CLASS);
    assert.equal(t.isAttached(), true);
    assert.equal(t.frames.length, 1);
    assert.deepEqual({ ...t.frames[0], theme: '', scheme: '', backgroundColor: '' }, {
      visible: true, x: 10, y: 20, width: 300, height: 400, theme: '', scheme: '', backgroundColor: '',
    });
    assert.deepEqual(t.actions, ['refresh']);

    t.moveTo({ left: 0, top: 0, right: 200, bottom: 100 });
    t.win.dispatchEvent(new Event('resize'));
    t.win.visualViewport.dispatchEvent(new Event('scroll'));
    assert.equal(t.frames.length, 1, 'waits for the animation frame');
    t.runFrame();
    await settle();
    assert.equal(t.frames.length, 2);
    assert.equal(t.frames[1]?.width, 200);

    t.win.dispatchEvent(new Event('scroll'));
    t.runFrame();
    await settle();
    assert.equal(t.frames.length, 2, 'an unchanged box is not sent again');
    assert.deepEqual(t.actions, ['refresh'], 'moving does not refresh');
    t.unmount();
  });

  it('hides under an outside overlay at once, ignores one inside, and refreshes when shown again', async () => {
    const t = setup();
    await settle();
    t.setOverlays([t.innerOverlay]);
    await settle();
    assert.equal(t.frames.length, 1);

    t.setOverlays([{}]);
    assert.deepEqual(t.frames.at(-1), { visible: false });
    assert.equal(t.hasFrameRequest(), false);
    await settle();

    t.setOverlays([]);
    await settle();
    assert.equal(t.frames.at(-1)?.visible, true);
    assert.deepEqual(t.actions, ['refresh', 'refresh']);
    t.unmount();
  });

  it('sends one request at a time and finishes with the latest box', async () => {
    const pending: ((ok: boolean) => void)[] = [];
    const t = setup({ accept: () => new Promise((done) => { pending.push(done); }) });
    t.setOverlays([{}]);
    t.setOverlays([]);
    t.setOverlays([{}]);
    assert.equal(t.frames.length, 1, 'the first request is still open');
    pending.shift()?.(true);
    await settle();
    assert.deepEqual(t.frames.slice(1), [{ visible: false }]);
    pending.shift()?.(true);
    await settle();
    assert.equal(t.frames.length, 2);
    t.unmount();
  });

  it('closes as refused when the first frame is refused or fails', async () => {
    for (const accept of [
      (spec: SwitcherFrameSpec) => Promise.resolve(!spec.visible),
      () => Promise.reject(new Error('no native host')),
    ]) {
      const t = setup({ accept });
      await settle();
      assert.deepEqual(t.closed, ['refused']);
      assert.equal(t.isAttached(), false);
      assert.deepEqual(t.frames.at(-1), { visible: false });
      assert.deepEqual(t.actions, []);
    }
  });

  it('stays open when a later move is refused', async () => {
    let accepting = true;
    const t = setup({ accept: () => Promise.resolve(accepting) });
    await settle();
    accepting = false;
    t.moveTo({ left: 0, top: 0, right: 50, bottom: 50 });
    t.win.dispatchEvent(new Event('resize'));
    t.runFrame();
    await settle();
    assert.equal(t.frames.length, 2);
    assert.deepEqual(t.closed, []);
    assert.equal(t.isAttached(), true);
    t.unmount();
  });

  it('closes once when the host app dismisses it, without asking it to hide', async () => {
    const t = setup();
    await settle();
    t.dismiss();
    t.dismiss();
    t.unmount();
    assert.deepEqual(t.closed, ['dismissed']);
    assert.equal(t.frames.length, 1);
    assert.equal(t.isAttached(), false);
  });

  it('teardown hides the native view, stops observing and reports nothing', async () => {
    const t = setup();
    await settle();
    assert.equal(t.observing(), 2);
    t.win.dispatchEvent(new Event('resize'));
    t.unmount();
    t.unmount();
    assert.deepEqual(t.frames.slice(1), [{ visible: false }]);
    assert.equal(t.hasFrameRequest(), false);
    assert.equal(t.observing(), 0);
    assert.equal(t.isAttached(), false);
    t.win.dispatchEvent(new Event('resize'));
    assert.equal(t.hasFrameRequest(), false);
    assert.deepEqual(t.closed, []);
  });
});
