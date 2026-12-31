// Behavioral unit tests for packages/workbench/ui/boot.ts entrypoint.
import assert from 'node:assert/strict';
import {registerHooks} from 'node:module';
import {describe, it} from 'node:test';

const g = globalThis as Record<string, unknown>;
const state = {
  mounts: [] as unknown[],
  intakes: [] as Array<{ wb: unknown; query: string }>,
  failIntake: false,
  handle: { kind: 'fake-workbench-handle' },
};
g['__bootTestState'] = state;

const SHELL_STUB = `data:text/javascript,${encodeURIComponent(
  'export function mountWorkbench(root) { const s = globalThis.__bootTestState; s.mounts.push(root); return s.handle; }',
)}`;
const INTAKE_STUB = `data:text/javascript,${encodeURIComponent(
  'export function attachWorkbenchNativeIntake(wb, q) { const s = globalThis.__bootTestState; if (s.failIntake) throw new Error("intake boom"); s.intakes.push({ wb, query: q }); }',
)}`;

registerHooks({
  resolve(specifier, context, nextResolve) {
    if (context.parentURL?.includes('/packages/workbench/ui/boot.ts')) {
      if (specifier === './shell') return { url: SHELL_STUB, shortCircuit: true };
      if (specifier === './native_intake') return { url: INTAKE_STUB, shortCircuit: true };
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

      const win2: Record<string, unknown> = {};
      g['window'] = win2;
      state.failIntake = true;
      await import('../boot.ts?case=intake-err');
      await new Promise((r) => setTimeout(r, 10));
      assert.equal(state.mounts.length, 3);
      assert.equal(win2['__impWorkbench'], state.handle);
      assert.equal(state.intakes.length, 1);
    } finally {
      if (prevDoc === undefined) delete g['document']; else g['document'] = prevDoc;
      if (prevWin === undefined) delete g['window']; else g['window'] = prevWin;
      delete g['__bootTestState'];
    }
  });
});
