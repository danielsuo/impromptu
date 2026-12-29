// Entrypoint booted by canonical `/` under strict per-request 128-bit nonced CSP (zero inline module script).
import { type WorkbenchHandle, mountWorkbench } from './shell';

declare global {
  interface Window {
    __impWorkbench?: WorkbenchHandle;
  }
}

const root = typeof document !== 'undefined' ? document.getElementById('imp-root') : null;
if (root) {
  const w = typeof window !== 'undefined' ? window : null;
  const q = w?.location?.search ?? '';
  const wb = mountWorkbench(root);
  if (w) {
    w.__impWorkbench = wb;
    void import('./native_intake').then((m) => m.attachWorkbenchNativeIntake(wb, q)).catch(() => {});
  }
}
