// Entrypoint booted by canonical `/` under strict per-request 128-bit nonced CSP (zero inline module script).
import { type WorkbenchHandle, mountWorkbench } from './shell';

declare global {
  interface Window {
    __impWorkbench?: WorkbenchHandle;
  }
}

const root = typeof document !== 'undefined' ? document.getElementById('imp-root') : null;
if (root) {
  const wb = mountWorkbench(root);
  if (typeof window !== 'undefined') {
    window.__impWorkbench = wb;
  }
}
