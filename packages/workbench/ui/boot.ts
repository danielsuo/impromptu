// Entrypoint booted by canonical `/` under strict per-request 128-bit nonced CSP (zero inline module script).
import type { WorkbenchNativeIntakeHandle } from './native_intake';
import { type WorkbenchHandle, mountWorkbench } from './shell';

declare global {
  interface Window {
    __impWorkbench?: WorkbenchHandle;
    ImpNativeIntake?: unknown;
    __impPendingNativeActions?: unknown;
    __impDispatchNativeAction?: ((payload: unknown) => boolean) | undefined;
  }
}

const EV = 'imp:native-action';
const REC = 'workbench.record.start';
const CAP = 'workbench.capture.open';
const root = typeof document !== 'undefined' ? document.getElementById('imp-root') : null;
if (root) {
  const w = typeof window !== 'undefined' ? window : null;
  const q = w?.location?.search ?? '';
  const wb = mountWorkbench(root);
  if (w) {
    w.__impWorkbench = wb;
    let dead = false;
    let h: WorkbenchNativeIntakeHandle | null = null;
    let lp: Promise<WorkbenchNativeIntakeHandle | null> | null = null;
    let detach = (): void => {};
    const load = (): Promise<WorkbenchNativeIntakeHandle | null> => {
      if (dead) return Promise.resolve(null);
      if (h) return Promise.resolve(h);
      return (lp ??= import('./native_intake').then((m) => {
        if (dead) return null;
        detach();
        return (h = m.attachWorkbenchNativeIntake(wb, q));
      }).catch(() => { lp = null; return null; }));
    };
    const hasPending = Array.isArray(w.__impPendingNativeActions) && w.__impPendingNativeActions.length > 0;
    if (w.ImpNativeIntake || hasPending || /(?:^|[?&])(?:action|share|share_(?:title|text|url))(?:=|&|$)/.test(q)) {
      void load();
    } else {
      const prev = w.__impDispatchNativeAction;
      const queue = (p: unknown): boolean => {
        if (dead) return false;
        const arr: unknown[] = Array.isArray(w.__impPendingNativeActions) ? w.__impPendingNativeActions : (w.__impPendingNativeActions = []);
        if (!arr.includes(p)) arr.push(p);
        void load();
        return false;
      };
      const onEv = (e: Event): void => { queue((e as CustomEvent<unknown>).detail); };
      w.__impDispatchNativeAction = queue;
      w.addEventListener?.(EV, onEv);
      const run = (rec: boolean) => (): { open: boolean } => {
        void load().then((x) => { if (x && !dead) void (rec ? x.openRecorder() : x.openCapture()); });
        return { open: true };
      };
      const base = { category: 'Capture', door: 'two-way' as const, capabilities: ['ui.navigate'] as const };
      const unreg = wb.registerPlugin?.({
        plugin: 'workbench',
        commands: [
          { ...base, id: REC, title: 'Start recording', description: 'Open the live audio recorder to capture and send a voice clip.', icon: 'mic', run: run(true) },
          { ...base, id: CAP, title: 'Quick capture', description: 'Open the quick capture composer for a new task, message, or draft.', icon: 'check-square', run: run(false) },
        ],
        slashAliases: [
          { slash: 'record', title: '/record', commandId: REC, description: 'Start a live audio recording', icon: 'mic' },
          { slash: 'capture', title: '/capture', commandId: CAP, description: 'Open quick capture for a task or note', icon: 'check-square' },
        ],
      });
      detach = () => {
        detach = () => {};
        w.removeEventListener?.(EV, onEv);
        if (w.__impDispatchNativeAction === queue) {
          if (prev) w.__impDispatchNativeAction = prev;
          else delete w.__impDispatchNativeAction;
        }
        unreg?.();
      };
    }
    const origDestroy = wb.destroy;
    if (typeof origDestroy === 'function') {
      wb.destroy = () => {
        dead = true;
        detach();
        h?.dispose();
        h = null;
        origDestroy.call(wb);
      };
    }
  }
}
