// Behavioral unit tests for packages/workbench/ui/boot.ts entrypoint.
import assert from 'node:assert/strict';
import {registerHooks} from 'node:module';
import {describe, it} from 'node:test';

type FakePlugin = {
  plugin: string;
  commands?: Array<{ id: string; run: () => unknown }>;
  slashAliases?: Array<{ slash: string; commandId: string }>;
};

const g = globalThis as Record<string, unknown>;
const state = {
  mounts: [] as unknown[],
  intakes: [] as Array<{ wb: unknown; query: string }>,
  intakeResolves: 0,
  failIntake: false,
  events: [] as string[],
  plugins: [] as FakePlugin[],
  opened: [] as string[],
  handle: { kind: 'fake-workbench-handle' } as Record<string, unknown>,
};
g['__bootTestState'] = state;

const SHELL_STUB = `data:text/javascript,${encodeURIComponent(
  'export function mountWorkbench(root) { const s = globalThis.__bootTestState; s.mounts.push(root); return s.handle; }',
)}`;
const INTAKE_STUB = `data:text/javascript,${encodeURIComponent(
  `export function attachWorkbenchNativeIntake(wb, q) {
    const s = globalThis.__bootTestState;
    if (s.failIntake) throw new Error("intake boom");
    s.events.push("attach");
    s.intakes.push({ wb, query: q });
    const w = globalThis.window;
    const prev = w && w.__impDispatchNativeAction;
    const real = (p) => { s.events.push("real:" + JSON.stringify(p)); return true; };
    if (w) w.__impDispatchNativeAction = real;
    return {
      openRecorder: async () => { s.opened.push("record"); },
      openCapture: async () => { s.opened.push("capture"); },
      dispose: () => {
        s.events.push("dispose");
        if (w && w.__impDispatchNativeAction === real) {
          if (prev) w.__impDispatchNativeAction = prev;
          else delete w.__impDispatchNativeAction;
        }
      },
    };
  }`,
)}`;

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (context.parentURL?.includes('/packages/workbench/ui/boot.ts')) {
      if (specifier === './shell') return { url: SHELL_STUB, shortCircuit: true };
      if (specifier === './native_intake') {
        state.intakeResolves += 1;
        return { url: INTAKE_STUB, shortCircuit: true };
      }
    }
    return nextResolve(specifier, context);
  },
});

describe('packages/workbench/ui/boot.ts', () => {
  it('mounts #imp-root, assigns window.__impWorkbench, attaches native intake, and handles missing root / intake errors', async () => {
    const prevDoc = g['document'];
    const prevWin = g['window'];
    try {
      // 1. Primary path (canonical URL without query so V8 LCOV attributes directly to boot.ts).
      const root = { id: 'imp-root' };
      const win: Record<string, unknown> = { location: { search: '?view=chat&share=1' } };
      g['document'] = { getElementById: (id: string) => (id === 'imp-root' ? root : null) };
      g['window'] = win;
      await import('../boot.ts');
      await new Promise((r) => setTimeout(r, 10));
      assert.deepEqual(state.mounts, [root]);
      assert.equal(win['__impWorkbench'], state.handle);
      assert.deepEqual(state.intakes, [{ wb: state.handle, query: '?view=chat&share=1' }]);

      // 2. Missing document and missing #imp-root are clean no-ops.
      delete g['document'];
      delete g['window'];
      await import('../boot.ts?case=nodoc');
      g['document'] = { getElementById: () => null };
      await import('../boot.ts?case=noroot');
      assert.equal(state.mounts.length, 1);

      // 3. Root present without window still mounts; native_intake failure is swallowed cleanly.
      const root2 = { id: 'imp-root-2' };
      g['document'] = { getElementById: () => root2 };
      await import('../boot.ts?case=nowin');
      assert.equal(state.mounts.length, 2);
      assert.equal(state.intakes.length, 1);

      const win2: Record<string, unknown> = { ImpNativeIntake: {} };
      g['window'] = win2;
      state.failIntake = true;
      await import('../boot.ts?case=intake-err');
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(state.mounts.length, 3);
      assert.equal(win2['__impWorkbench'], state.handle);
      assert.equal(state.intakes.length, 1);

      // 4. Plain web `/` defers native_intake, registers /record + /capture stubs immediately,
      //    queues & deduplicates __impDispatchNativeAction + imp:native-action, detaches before
      //    attachWorkbenchNativeIntake, and restores previous dispatch cleanly on destroy/dispose.
      state.failIntake = false;
      const makeFakeWin = (extra: Record<string, unknown> = {}) => {
        const listeners = new Map<string, Set<(ev: unknown) => void>>();
        const w: Record<string, unknown> = {
          location: { search: '' },
          addEventListener: (t: string, fn: (ev: unknown) => void) => {
            if (!listeners.has(t)) listeners.set(t, new Set());
            listeners.get(t)!.add(fn);
          },
          removeEventListener: (t: string, fn: (ev: unknown) => void) => {
            listeners.get(t)?.delete(fn);
          },
          ...extra,
        };
        return { w, listeners };
      };
      const makeFakeHandle = () => ({
        kind: 'fake-wb',
        registerPlugin: (p: FakePlugin) => {
          state.plugins.push(p);
          return () => { state.events.push('unreg'); };
        },
        destroy: () => { state.events.push('wb-destroy'); },
      });

      const prevResolves = state.intakeResolves;
      state.events = [];
      state.plugins = [];
      state.handle = makeFakeHandle();
      const prevDispatch = () => false;
      const { w: plainWin, listeners } = makeFakeWin({ __impDispatchNativeAction: prevDispatch });
      g['window'] = plainWin;
      await import('../boot.ts?case=plain-defer');
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(state.intakeResolves, prevResolves, 'plain / must not import native_intake on boot');
      assert.equal(state.plugins.length, 1);
      assert.deepEqual(state.plugins[0]!.commands?.map((c) => c.id), [
        'workbench.record.start',
        'workbench.capture.open',
      ]);
      assert.deepEqual(state.plugins[0]!.slashAliases?.map((a) => a.slash), ['record', 'capture']);

      const payload = { type: 'shortcut', action: 'record' };
      const payload2 = { type: 'shortcut', action: 'search' };
      const stubDispatch = plainWin['__impDispatchNativeAction'] as (p: unknown) => boolean;
      assert.equal(stubDispatch(payload), false);
      for (const fn of listeners.get('imp:native-action') ?? []) {
        fn({ detail: payload });
        fn({ detail: payload2 });
      }
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(state.intakeResolves, prevResolves + 1);
      assert.deepEqual(plainWin['__impPendingNativeActions'], [payload, payload2]);
      assert.deepEqual(state.events, ['unreg', 'attach']);
      assert.equal(listeners.get('imp:native-action')?.size ?? 0, 0);
      (state.handle['destroy'] as () => void)();
      assert.equal(plainWin['__impDispatchNativeAction'], prevDispatch);
      assert.deepEqual(state.events, ['unreg', 'attach', 'dispose', 'wb-destroy']);

      // 5. Invoking stub /record or /capture loads native_intake on demand and opens the surface;
      //    destroying before load detaches stubs without ever importing native_intake.
      for (const [idx, kind, cmdId] of [
        [1, 'record', 'workbench.record.start'],
        [2, 'capture', 'workbench.capture.open'],
      ] as const) {
        state.events = [];
        state.plugins = [];
        state.opened = [];
        state.handle = makeFakeHandle();
        const { w } = makeFakeWin({ location: { search: '?view=chat' } });
        g['window'] = w;
        const r0 = state.intakeResolves;
        await import(`../boot.ts?case=cmd-${idx}`);
        assert.equal(state.intakeResolves, r0);
        const cmd = state.plugins[0]!.commands!.find((c) => c.id === cmdId)!;
        assert.deepEqual(cmd.run(), { open: true });
        await new Promise((r) => setTimeout(r, 10));
        assert.equal(state.intakeResolves, r0 + 1);
        assert.deepEqual(state.opened, [kind]);
        assert.deepEqual(state.events, ['unreg', 'attach']);
      }

      state.events = [];
      state.plugins = [];
      state.handle = makeFakeHandle();
      const { w: deadWin, listeners: deadListeners } = makeFakeWin();
      g['window'] = deadWin;
      const rDead = state.intakeResolves;
      await import('../boot.ts?case=destroy-before-load');
      (state.handle['destroy'] as () => void)();
      assert.equal(state.intakeResolves, rDead);
      assert.equal(deadWin['__impDispatchNativeAction'], undefined);
      assert.equal(deadListeners.get('imp:native-action')?.size ?? 0, 0);
      assert.deepEqual(state.events, ['unreg', 'wb-destroy']);

      // 6. Non-empty __impPendingNativeActions and intake query params load eagerly.
      for (const [tag, extra] of [
        ['pending', { __impPendingNativeActions: [{ type: 'shortcut', action: 'capture' }] }],
        ['action', { location: { search: '?action=record' } }],
        ['share-url', { location: { search: '?share_url=https%3A%2F%2Fexample.com' } }],
      ] as const) {
        state.handle = makeFakeHandle();
        g['window'] = makeFakeWin(extra).w;
        const r0 = state.intakeResolves;
        await import(`../boot.ts?case=eager-${tag}`);
        await new Promise((r) => setTimeout(r, 10));
        assert.equal(state.intakeResolves, r0 + 1, `${tag} must import native_intake eagerly`);
      }
    } finally {
      if (prevDoc === undefined) delete g['document']; else g['document'] = prevDoc;
      if (prevWin === undefined) delete g['window']; else g['window'] = prevWin;
      delete g['__bootTestState'];
    }
  });
});
